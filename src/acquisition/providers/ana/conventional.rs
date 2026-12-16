//! HidroWeb conventional daily CSV parsing, extracted from the original importer.
use crate::acquisition::providers::ana::hidroweb::{
    self, PortalConfig, RequestRateLimiter, fetch_public_authenticated_json,
};
use crate::acquisition::{Batch, DateRange, SeriesBuilder};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate};
use csv::{ReaderBuilder, StringRecord};
use encoding_rs::WINDOWS_1252;
use std::fs::File;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read,
};
const RAIN_PRODUCT: &str = "hidroweb-conventional-chuvas-csv";
const STAGE_PRODUCT: &str = "hidroweb-conventional-cotas-csv";
const DISCHARGE_PRODUCT: &str = "hidroweb-conventional-vazoes-csv";
// Native archive member, canonical variable and source product.
const SERIES: &[(&str, &str, &str)] = &[
    ("Chuvas.csv", "precipitation", RAIN_PRODUCT),
    ("Cotas.csv", "water_level", STAGE_PRODUCT),
    ("Vazoes.csv", "discharge", DISCHARGE_PRODUCT),
];

#[derive(Clone)]
struct VariableInfo {
    code: String,
    unit: String,
    interval: String,
    statistic: String,
    description: String,
    product: String,
    source_column: String,
}

struct SourceMetadata {
    consistency: HashMap<String, String>,
    measurement_types: HashMap<String, String>,
    stage_measurement_types: HashMap<String, String>,
    discharge_methods: HashMap<String, String>,
    daily_modes: HashMap<String, String>,
    statuses: HashMap<String, String>,
}

struct ParseState<'a> {
    station_code: &'a str,
    range: DateRange,
    source_timezone: Option<crate::store::Timezone>,
    groups: BTreeMap<String, SeriesBuilder>,
    warnings: Vec<String>,
}
/// Parse one supported station CSV without aggregation, timezone conversion or rounding.
pub fn parse_csv(
    bytes: &[u8],
    station: &str,
    product: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<(Vec<Batch>, Vec<String>)> {
    let (_, _, product) = SERIES
        .iter()
        .find(|(native, code, _)| *native == product || *code == product)
        .context("unsupported ANA conventional CSV product")?;
    let mut state = ParseState {
        station_code: station,
        range,
        source_timezone: source_timezone.cloned(),
        groups: BTreeMap::new(),
        warnings: Vec::new(),
    };
    parse_csv_file(&mut state, product, product, bytes)?;
    Ok((
        state
            .groups
            .into_values()
            .map(SeriesBuilder::finish)
            .collect::<Result<_>>()?,
        state.warnings,
    ))
}
pub fn parse_zip(
    reader: impl Read + std::io::Seek,
    station: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
    variables: &[String],
    mut emit: impl FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    let mut archive = zip::ZipArchive::new(reader)?;
    ensure!(archive.len() <= 32, "too many ANA ZIP entries");
    let mut names = HashSet::new();
    let mut total = 0;
    let mut supported = 0;
    let mut warnings = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        ensure!(names.insert(name.clone()), "duplicate ANA ZIP entry");
        ensure!(
            !name.contains('/') && !name.contains('\\') && name.starts_with(&format!("{station}_")),
            "unexpected ANA ZIP entry name"
        );
        total += entry.size();
        ensure!(
            entry.size() <= 64 * 1024 * 1024 && total <= 128 * 1024 * 1024,
            "ANA ZIP exceeds decompression limits"
        );
        let mut bytes = Vec::new();
        entry.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 64 * 1024 * 1024, "ANA CSV too large");
        let suffix = name.strip_prefix(&format!("{station}_")).unwrap();
        if let Some((_, variable, _)) = SERIES.iter().find(|(native, _, _)| *native == suffix) {
            supported += 1;
            if !variables.is_empty() && !variables.iter().any(|v| v == *variable) {
                continue;
            }
            let (batches, issues) = parse_csv(&bytes, station, suffix, range, source_timezone)?;
            warnings.extend(issues);
            for batch in batches {
                emit(batch)?;
            }
        } else if [
            "Clima.csv",
            "ResumoDescarga.csv",
            "Sedimentos.csv",
            "QualAgua.csv",
            "CurvaDescarga.csv",
            "PerfilTransversal.csv",
        ]
        .contains(&suffix)
        {
            warnings.push(format!("skipped unsupported source product {name}"));
        } else {
            bail!("unknown ANA source product {name}");
        }
    }
    ensure!(
        supported > 0,
        "ANA archive contains no supported daily products"
    );
    Ok(warnings)
}
#[derive(Clone, Copy)]
enum CsvKind {
    Rain,
    Stage,
    Discharge,
}

fn parse_csv_file(
    state: &mut ParseState<'_>,
    name: &str,
    product: &str,
    bytes: &[u8],
) -> Result<()> {
    let kind = match product {
        RAIN_PRODUCT => CsvKind::Rain,
        STAGE_PRODUCT => CsvKind::Stage,
        DISCHARGE_PRODUCT => CsvKind::Discharge,
        _ => bail!("unsupported ANA parser product"),
    };
    let decoded = decode_csv(bytes)?;
    let (header_offset, metadata) = parse_preamble(&decoded, kind)
        .with_context(|| format!("reading ANA CSV preamble in {name}"))?;
    let mut reader = ReaderBuilder::new()
        .delimiter(b';')
        .flexible(true)
        .from_reader(&decoded.as_bytes()[header_offset..]);
    let headers = reader.headers()?.clone();
    let columns = index_headers(&headers)?;
    let known_columns = validate_headers(&columns, kind)?;
    let mut row_number = 0_u64;
    for record in reader.records() {
        let record = record?;
        if record.iter().all(|value| value.trim().is_empty()) {
            continue;
        }
        row_number += 1;
        ensure!(
            record.len() >= headers.len(),
            "ANA CSV row {row_number} has fewer fields than its header ({} < {})",
            record.len(),
            headers.len()
        );
        ensure!(
            record.len() <= headers.len()
                || record
                    .iter()
                    .skip(headers.len())
                    .all(|value| value.trim().is_empty()),
            "ANA CSV row {row_number} contains unexpected nonempty values beyond the header"
        );
        for (index, header) in headers.iter().enumerate() {
            if !known_columns.contains(header) {
                ensure!(
                    record.get(index).unwrap_or("").trim().is_empty(),
                    "ANA CSV row {row_number} has a nonempty value in unverified source column {header:?}"
                );
            }
        }
        let source_station = field(&record, &columns, "EstacaoCodigo");
        ensure!(
            source_station == state.station_code,
            "ANA CSV station code does not match the requested station"
        );
        let consistency = field(&record, &columns, "NivelConsistencia").trim();
        ensure!(
            consistency == "1" || consistency == "2",
            "ANA row has an unknown or missing consistency code"
        );
        metadata
            .consistency
            .get(consistency)
            .context("ANA row has an unknown or missing consistency code")?;
        let raw_date = field(&record, &columns, "Data");
        let month_date = NaiveDate::parse_from_str(raw_date.trim(), "%d/%m/%Y")
            .with_context(|| format!("invalid ANA source date in row {row_number}"))?;
        ensure!(
            month_date.day() == 1,
            "ANA monthly CSV row is not dated on the first day of its month"
        );
        match kind {
            CsvKind::Rain => {
                parse_rain_row(state, &record, &columns, &metadata, consistency, month_date)?
            }
            CsvKind::Stage => parse_stage_or_discharge_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                month_date,
                row_number,
                false,
            )?,
            CsvKind::Discharge => parse_stage_or_discharge_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                month_date,
                row_number,
                true,
            )?,
        }
    }
    Ok(())
}

pub(super) fn decode_csv(bytes: &[u8]) -> Result<String> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_owned());
    }
    let (text, _, _) = WINDOWS_1252.decode(bytes);
    Ok(text.into_owned())
}

fn parse_preamble(text: &str, kind: CsvKind) -> Result<(usize, SourceMetadata)> {
    let mut offset = 0;
    let mut header_offset = None;
    let mut consistency = HashMap::new();
    let mut measurement_types = HashMap::new();
    let mut stage_measurement_types = HashMap::new();
    let mut discharge_methods = HashMap::new();
    let mut daily_modes = HashMap::new();
    let mut statuses = HashMap::new();
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']).trim();
        if line.starts_with("EstacaoCodigo;NivelConsistencia;Data;") {
            header_offset = Some(offset);
            break;
        }
        if let Some((label, value)) = line.split_once(':') {
            match label.trim() {
                "NivelConsistencia" => consistency = parse_code_dictionary(value),
                "TipoMedicaoChuvas" => measurement_types = parse_code_dictionary(value),
                "TipoMedicaoCotas" => stage_measurement_types = parse_code_dictionary(value),
                "MetodoObtencaoVazoes" => discharge_methods = parse_code_dictionary(value),
                "MediaDiaria" => {
                    daily_modes.insert("0".to_owned(), "instantaneous".to_owned());
                    daily_modes.insert("1".to_owned(), "daily_mean".to_owned());
                }
                "Status" => statuses = parse_code_dictionary(value),
                _ => {}
            }
        }
        offset += raw_line.len();
    }
    let header_offset = header_offset.context("ANA CSV header was not found after its preamble")?;
    ensure!(
        consistency.contains_key("1") && consistency.contains_key("2"),
        "ANA CSV does not describe its source consistency levels"
    );
    ensure!(
        !statuses.is_empty(),
        "ANA CSV does not describe its status codes"
    );
    match kind {
        CsvKind::Rain => ensure!(
            measurement_types.contains_key("1")
                && measurement_types.contains_key("2")
                && measurement_types.contains_key("3"),
            "ANA rainfall CSV does not describe its measurement types"
        ),
        CsvKind::Stage => {
            ensure!(
                !stage_measurement_types.is_empty(),
                "ANA stage CSV does not describe its measurement types"
            );
            ensure!(
                !daily_modes.is_empty(),
                "ANA stage CSV does not describe MediaDiaria"
            );
        }
        CsvKind::Discharge => {
            ensure!(
                !discharge_methods.is_empty(),
                "ANA discharge CSV does not describe its methods"
            );
            ensure!(
                !daily_modes.is_empty(),
                "ANA discharge CSV does not describe MediaDiaria"
            );
        }
    }
    Ok((
        header_offset,
        SourceMetadata {
            consistency,
            measurement_types,
            stage_measurement_types,
            discharge_methods,
            daily_modes,
            statuses,
        },
    ))
}

fn parse_code_dictionary(value: &str) -> HashMap<String, String> {
    value
        .split([',', ';'])
        .filter_map(|item| {
            let (code, label) = item.split_once('=')?;
            Some((code.trim().to_owned(), label.trim().to_owned()))
        })
        .collect()
}

fn index_headers(headers: &StringRecord) -> Result<HashMap<String, usize>> {
    let mut columns = HashMap::new();
    for (index, header) in headers.iter().enumerate() {
        ensure!(
            !header.trim().is_empty(),
            "ANA CSV header has an unnamed column"
        );
        ensure!(
            columns.insert(header.to_owned(), index).is_none(),
            "ANA CSV contains a duplicate column name"
        );
    }
    Ok(columns)
}

fn validate_headers(columns: &HashMap<String, usize>, kind: CsvKind) -> Result<HashSet<String>> {
    let mut required = ["EstacaoCodigo", "NivelConsistencia", "Data"]
        .into_iter()
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    let (daily_prefix, ignored_summary): (&str, &[&str]) = match kind {
        CsvKind::Rain => {
            required.insert("TipoMedicaoChuvas".to_owned());
            (
                "Chuva",
                &[
                    "Maxima",
                    "Total",
                    "DiaMaxima",
                    "NumDiasDeChuva",
                    "MaximaStatus",
                    "TotalStatus",
                    "NumDiasDeChuvaStatus",
                    "TotalAnual",
                    "TotalAnualStatus",
                ],
            )
        }
        CsvKind::Stage => {
            required.insert("MediaDiaria".to_owned());
            required.insert("TipoMedicaoCotas".to_owned());
            (
                "Cota",
                &[
                    "Maxima",
                    "Minima",
                    "Media",
                    "DiaMaxima",
                    "DiaMinima",
                    "MaximaStatus",
                    "MinimaStatus",
                    "MediaStatus",
                    "MediaAnual",
                    "MediaAnualStatus",
                ],
            )
        }
        CsvKind::Discharge => {
            required.insert("MediaDiaria".to_owned());
            required.insert("MetodoObtencaoVazoes".to_owned());
            (
                "Vazao",
                &[
                    "Maxima",
                    "Minima",
                    "Media",
                    "DiaMaxima",
                    "DiaMinima",
                    "MaximaStatus",
                    "MinimaStatus",
                    "MediaStatus",
                    "MediaAnual",
                    "MediaAnualStatus",
                ],
            )
        }
    };
    if !matches!(kind, CsvKind::Rain) {
        ensure!(
            columns.contains_key("Hora") || columns.contains_key("hora"),
            "ANA level or flow CSV is missing verified source hour column 'Hora' or 'hora'"
        );
    }
    for day in 1..=31 {
        required.insert(format!("{daily_prefix}{day:02}"));
        required.insert(format!("{daily_prefix}{day:02}Status"));
    }
    for name in &required {
        ensure!(
            columns.contains_key(name),
            "ANA CSV is missing verified source column {name:?}"
        );
    }
    let mut known = required;
    known.extend(
        ignored_summary
            .iter()
            .filter(|name| columns.contains_key(**name))
            .map(|name| (*name).to_owned()),
    );
    if columns.contains_key("Hora") {
        known.insert("Hora".to_owned());
    }
    if columns.contains_key("hora") {
        known.insert("hora".to_owned());
    }
    Ok(known)
}

fn field<'a>(record: &'a StringRecord, columns: &HashMap<String, usize>, name: &str) -> &'a str {
    columns
        .get(name)
        .and_then(|index| record.get(*index))
        .unwrap_or("")
}

fn field_any<'a>(
    record: &'a StringRecord,
    columns: &HashMap<String, usize>,
    names: &[&str],
) -> &'a str {
    names
        .iter()
        .find_map(|name| columns.get(*name).and_then(|index| record.get(*index)))
        .unwrap_or("")
}

#[allow(clippy::too_many_arguments)]
fn parse_rain_row(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    month_date: NaiveDate,
) -> Result<()> {
    let measurement_type = field(record, columns, "TipoMedicaoChuvas").trim();
    let measurement_label = metadata
        .measurement_types
        .get(measurement_type)
        .context("ANA rainfall row has an unknown or missing measurement type")?
        .clone();
    let info = VariableInfo {
        code: format!("ana_rain_type{measurement_type}_daily"),
        unit: "mm".to_owned(),
        interval: "day".to_owned(),
        statistic: "daily_total".to_owned(),
        description: format!("Daily rainfall ({measurement_label})"),
        product: RAIN_PRODUCT.to_owned(),
        source_column: "ChuvaNN (calendar day)".to_owned(),
    };
    for day in 1..=31 {
        let value_column = format!("Chuva{day:02}");
        let status_column = format!("Chuva{day:02}Status");
        let raw_value = field(record, columns, &value_column);
        let raw_status = field(record, columns, &status_column);
        let date = match month_date.with_day(day) {
            Some(date) => date,
            None => {
                omit_invalid_calendar_day(state, RAIN_PRODUCT, raw_value, raw_status, metadata)?;
                continue;
            }
        };
        emit_value(
            state,
            info.clone(),
            consistency,
            &date.format("%Y-%m-%d").to_string(),
            date,
            raw_value,
            raw_status,
            metadata,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_stage_or_discharge_row(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    month_date: NaiveDate,
    row_number: u64,
    discharge: bool,
) -> Result<()> {
    let (product, family, measurement_code, measurement_label, unit, source_prefix) = if discharge {
        let method = field(record, columns, "MetodoObtencaoVazoes").trim();
        let label = metadata
            .discharge_methods
            .get(method)
            .context("ANA discharge row has an unknown or missing method code")?
            .clone();
        (
            DISCHARGE_PRODUCT,
            "discharge",
            method,
            label,
            "m3/s",
            "Vazao",
        )
    } else {
        let method = field(record, columns, "TipoMedicaoCotas").trim();
        let label = metadata
            .stage_measurement_types
            .get(method)
            .context("ANA stage row has an unknown or missing measurement type")?
            .clone();
        (STAGE_PRODUCT, "stage", method, label, "cm", "Cota")
    };
    let daily_mode = field(record, columns, "MediaDiaria").trim();
    let daily_mode_label = metadata
        .daily_modes
        .get(daily_mode)
        .context("ANA level or flow row has an unknown or missing MediaDiaria code")?;
    let raw_hour = field_any(record, columns, &["Hora", "hora"]).trim();
    let hour = if raw_hour.is_empty() {
        None
    } else {
        Some(
            chrono::NaiveTime::parse_from_str(raw_hour, "%H:%M")
                .with_context(|| format!("invalid ANA source hour in row {row_number}"))?,
        )
    };
    let hour_text = hour.map(|value| value.format("%H:%M").to_string());
    let hour_code = hour.map_or_else(
        || "none".to_owned(),
        |value| value.format("%H%M").to_string(),
    );
    let source_code = if discharge { "method" } else { "type" };
    let info = VariableInfo {
        code: format!(
            "ana_{family}_{source_code}{measurement_code}_md{daily_mode}_h{hour_code}_daily"
        ),
        unit: unit.to_owned(),
        interval: "day".to_owned(),
        statistic: if daily_mode == "1" {
            "daily_mean"
        } else {
            "instantaneous"
        }
        .to_owned(),
        description: format!(
            "Daily {family} ({measurement_label}; {daily_mode_label}; hour {hour_code})"
        ),
        product: product.to_owned(),
        source_column: format!("{source_prefix}NN (calendar day)"),
    };
    for day in 1..=31 {
        let value_column = format!("{source_prefix}{day:02}");
        let status_column = format!("{source_prefix}{day:02}Status");
        let raw_value = field(record, columns, &value_column);
        let raw_status = field(record, columns, &status_column);
        let date = match month_date.with_day(day) {
            Some(date) => date,
            None => {
                omit_invalid_calendar_day(state, product, raw_value, raw_status, metadata)?;
                continue;
            }
        };
        let observed_at = hour_text.as_ref().map_or_else(
            || date.format("%Y-%m-%d").to_string(),
            |hour| format!("{date}T{hour}"),
        );
        emit_value(
            state,
            info.clone(),
            consistency,
            &observed_at,
            date,
            raw_value,
            raw_status,
            metadata,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_value(
    state: &mut ParseState<'_>,
    info: VariableInfo,
    consistency: &str,
    observed_at: &str,
    date: NaiveDate,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
) -> Result<()> {
    validate_status(raw_status, metadata)?;
    if !state.range.contains(date) {
        return Ok(());
    }
    let (_, variable, _) = SERIES
        .iter()
        .find(|(_, _, product)| *product == info.product)
        .context("unsupported ANA conventional measurement product")?;
    let key = format!(
        "ana/conventional/{}/{}/{}/consistency{}",
        state.station_code, variable, info.code, consistency
    );
    let basis = crate::store::TimeBasis::from_label(
        observed_at,
        if observed_at.len() == 10 {
            None
        } else {
            state.source_timezone.as_ref()
        },
    )?;
    let builder = state.groups.entry(key.clone()).or_insert_with(|| {
        let mut b = SeriesBuilder::new(
            &key,
            "ana",
            "conventional",
            state.station_code,
            variable,
            &info.unit,
            &info.statistic,
            basis,
        )
        .with_cadence(86_400);
        b.dataset
            .attributes
            .insert("measurement".into(), info.description);
        b.dataset
            .attributes
            .insert("source_definition".into(), info.code);
        b.dataset
            .attributes
            .insert("consistency".into(), consistency.into());
        b.dataset
            .attributes
            .insert("interval".into(), info.interval);
        b.dataset
            .attributes
            .insert("source_column".into(), info.source_column);
        b
    });
    builder.push(observed_at, parse_value(raw_value)?)
}
fn validate_status<'a>(
    raw_status: &'a str,
    metadata: &'a SourceMetadata,
) -> Result<Option<String>> {
    if raw_status.trim().is_empty() {
        return Ok(None);
    }
    metadata
        .statuses
        .get(raw_status.trim())
        .cloned()
        .map(Some)
        .context("ANA CSV contains an unknown status code")
}

fn omit_invalid_calendar_day(
    state: &mut ParseState<'_>,
    product: &str,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
) -> Result<()> {
    validate_status(raw_status, metadata)?;
    if !raw_value.trim().is_empty() && !state.warnings.iter().any(|w| w.contains(product)) {
        state.warnings.push(format!(
            "omitted fields outside their calendar month in {product}"
        ));
    }
    Ok(())
}

fn parse_value(raw_value: &str) -> Result<Option<f64>> {
    let value = raw_value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let normalized = value.replace(',', ".");
    let parsed = normalized
        .parse::<f64>()
        .with_context(|| "ANA source contains a nonnumeric measurement")?;
    ensure!(parsed.is_finite(), "ANA source measurement is not finite");
    Ok(Some(parsed))
}

pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let code = request.station()?;
    if path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
    {
        let warnings = parse_zip(
            File::open(path)?,
            code,
            request.range,
            request.source_timezone.as_ref(),
            &request.variables,
            &mut *emit,
        )?;
        Ok(warnings)
    } else {
        let name = path.file_name().unwrap().to_string_lossy();
        let filename = name.to_ascii_lowercase();
        let (_, variable, _) = SERIES
            .iter()
            .find(|(native, _, _)| filename.ends_with(&native.to_ascii_lowercase()))
            .context("name ANA CSV as Chuvas.csv, Cotas.csv or Vazoes.csv")?;
        if !request.variables.is_empty() && !request.variables.iter().any(|v| v == *variable) {
            return Ok(Vec::new());
        }
        let (batches, warnings) = parse_csv(
            &std::fs::read(path)?,
            code,
            variable,
            request.range,
            request.source_timezone.as_ref(),
        )?;
        for batch in batches {
            emit(batch)?;
        }
        Ok(warnings)
    }
}

const API: &str = "https://www.snirh.gov.br/hidroweb/rest/api/";

pub(crate) fn fetch(
    request: &crate::acquisition::Request,
    _path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let client = hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, "fetch", &mut limiter)?;
    let mut warnings_out = Vec::new();

    let catalog = if request.stations.is_empty() {
        conventional_codes(&client, &portal, &mut limiter)?
    } else {
        request
            .stations
            .iter()
            .map(|s| (s.clone(), crate::store::Station::new("ana", s)))
            .collect()
    };
    for (code, metadata) in catalog {
        let url = format!(
            "{API}documento/download/files?codigoestacao={code}&tipodocumento=csv&forcenewfiles=N"
        );
        let bytes = fetch_public_authenticated_json(
            &client,
            &portal,
            "fetch",
            &mut limiter,
            &url,
            64 * 1024 * 1024,
            "downloading ANA conventional archive",
        )?;
        let warnings = parse_zip(
            std::io::Cursor::new(bytes),
            &code,
            request.range,
            request.source_timezone.as_ref(),
            &request.variables,
            |mut batch| {
                batch.dataset.station = Some(metadata.clone());
                emit(batch)
            },
        )?;
        warnings_out.extend(warnings);
    }

    Ok(warnings_out)
}
fn conventional_codes(
    client: &reqwest::blocking::Client,
    portal: &PortalConfig,
    limiter: &mut RequestRateLimiter,
) -> Result<BTreeMap<String, crate::store::Station>> {
    let mut codes = std::collections::BTreeMap::new();
    let mut total = None;
    for page in 0..1000 {
        let url = format!(
            "https://www.snirh.gov.br/hidroweb/rest/api/dadosHistoricos?page={page}&size=100"
        );
        let bytes = fetch_public_authenticated_json(
            client,
            portal,
            "catalog",
            limiter,
            &url,
            4 * 1024 * 1024,
            "loading ANA conventional catalog",
        )?;
        let v: serde_json::Value = serde_json::from_slice(&bytes)?;
        total = Some(
            v["totalElements"]
                .as_u64()
                .context("missing ANA catalog total")?,
        );
        for row in v["content"]
            .as_array()
            .context("missing ANA catalog content")?
        {
            let id = &row["id"];
            let id = id
                .as_str()
                .map(str::to_owned)
                .or_else(|| id.as_u64().map(|n| n.to_string()))
                .context("invalid ANA station code")?;
            ensure!(
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
                "invalid ANA station code"
            );
            let text = |key: &str| {
                row.get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            };
            let number = |key: &str| -> Result<Option<f64>> {
                match row.get(key).filter(|v| !v.is_null()) {
                    None => Ok(None),
                    Some(v) => {
                        let n = v
                            .as_f64()
                            .or_else(|| v.as_str()?.parse().ok())
                            .context("invalid ANA station coordinate")?;
                        ensure!(n.is_finite(), "nonfinite ANA station coordinate");
                        Ok(Some(n))
                    }
                }
            };
            let metadata = crate::store::Station {
                provider: "ana".into(),
                code: id.clone(),
                name: text("nome"),
                municipality: text("nomeMunicipio"),
                uf: text("nomeEstado"),
                latitude: number("latitude")?,
                longitude: number("longitude")?,
                elevation_m: number("altitude")?,
                ..Default::default()
            };
            ensure!(
                codes.insert(id, metadata).is_none(),
                "duplicate ANA catalog station"
            );
        }
        if v["last"]
            .as_bool()
            .context("missing ANA catalog last flag")?
        {
            break;
        }
    }
    ensure!(total == Some(codes.len() as u64), "incomplete ANA catalog");
    Ok(codes)
}
pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    super::validate_stations(request)?;
    request.variables(&SERIES.iter().map(|(_, code, _)| *code).collect::<Vec<_>>())
}

//! INMET automatic annual archive parser, using the original verified column mappings.
use crate::acquisition::options::StationOption;
pub(crate) const STATION_OPTIONS: &[StationOption] =
    &[StationOption::State, StationOption::Cadence];
use crate::acquisition::{Batch, DateRange, SeriesBuilder};
use crate::store::Station;
use anyhow::{Context, Result, bail, ensure};
use chrono::Datelike;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use std::fs::File;
use std::{
    collections::HashSet,
    io::{self, Read},
};
use std::{io::Seek, time::Duration};
#[derive(Clone, Copy)]
pub struct Variable {
    pub code: &'static str,
    pub unit: &'static str,
    pub interval: &'static str,
    pub statistic: &'static str,
    pub description: &'static str,
}
const MAX_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ARCHIVE_DECOMPRESSED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_CSV_RECORD_BYTES: usize = 64 * 1024;
const MAX_HEADER_COLUMNS: usize = 64;
pub const VARIABLES: [Variable; 17] = [
    Variable {
        code: "precipitation",
        unit: "mm",
        interval: "hourly",
        statistic: "total",
        description: "Precipitation",
    },
    Variable {
        code: "pressure_surface",
        unit: "hPa",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Station pressure",
    },
    Variable {
        code: "pressure_surface_max",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum station pressure",
    },
    Variable {
        code: "pressure_surface_min",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum station pressure",
    },
    Variable {
        code: "radiation_solar_surface_downward",
        unit: "kJ/m2",
        interval: "hourly",
        statistic: "total",
        description: "Global solar radiation",
    },
    Variable {
        code: "temperature_air",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Dry-bulb air temperature",
    },
    Variable {
        code: "temperature_dew_point",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Dew-point temperature",
    },
    Variable {
        code: "temperature_air_max",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum air temperature",
    },
    Variable {
        code: "temperature_air_min",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum air temperature",
    },
    Variable {
        code: "temperature_dew_point_max",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum dew-point temperature",
    },
    Variable {
        code: "temperature_dew_point_min",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum dew-point temperature",
    },
    Variable {
        code: "humidity_relative_max",
        unit: "%",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum relative humidity",
    },
    Variable {
        code: "humidity_relative_min",
        unit: "%",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum relative humidity",
    },
    Variable {
        code: "humidity_relative",
        unit: "%",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Relative humidity",
    },
    Variable {
        code: "wind_direction",
        unit: "degree",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Wind direction",
    },
    Variable {
        code: "wind_gust_max",
        unit: "m/s",
        interval: "hourly",
        statistic: "maximum",
        description: "Maximum wind gust",
    },
    Variable {
        code: "wind_speed",
        unit: "m/s",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Wind speed",
    },
];

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn parse_metadata_number(value: &str) -> Option<f64> {
    parse_numeric_text(value).ok()
}

fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(value) => value.to_owned(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

struct BoundedCsvReader<'a, R> {
    inner: R,
    archive_bytes: &'a mut u64,
    entry_bytes: u64,
    archive_limit: u64,
    entry_limit: u64,
    record_limit: usize,
    record_bytes: usize,
    in_quotes: bool,
    quote_pending: bool,
    field_start: bool,
}

impl<'a, R> BoundedCsvReader<'a, R> {
    fn new(inner: R, archive_bytes: &'a mut u64) -> Self {
        Self::with_limits(
            inner,
            archive_bytes,
            MAX_ARCHIVE_DECOMPRESSED_BYTES,
            MAX_ENTRY_BYTES,
            MAX_CSV_RECORD_BYTES,
        )
    }

    fn with_limits(
        inner: R,
        archive_bytes: &'a mut u64,
        archive_limit: u64,
        entry_limit: u64,
        record_limit: usize,
    ) -> Self {
        Self {
            inner,
            archive_bytes,
            entry_bytes: 0,
            archive_limit,
            entry_limit,
            record_limit,
            record_bytes: 0,
            in_quotes: false,
            quote_pending: false,
            field_start: true,
        }
    }

    fn check_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            self.record_bytes += 1;
            if self.record_bytes > self.record_limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("CSV record exceeds {} bytes", self.record_limit),
                ));
            }
            if self.quote_pending {
                self.quote_pending = false;
                if byte == b'"' {
                    index += 1;
                    continue;
                }
                self.in_quotes = false;
            }
            if self.in_quotes {
                if byte == b'"' {
                    self.quote_pending = true;
                }
            } else if byte == b'"' && self.field_start {
                self.in_quotes = true;
                self.field_start = false;
            } else if byte == b';' {
                self.field_start = true;
            } else if byte == b'\n' {
                self.record_bytes = 0;
                self.field_start = true;
            } else if byte != b'\r' {
                self.field_start = false;
            }
            index += 1;
        }
        Ok(())
    }
}

impl<R: Read> Read for BoundedCsvReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let archive_left = self.archive_limit.saturating_sub(*self.archive_bytes);
        let entry_left = self.entry_limit.saturating_sub(self.entry_bytes);
        let probe_len = archive_left
            .min(entry_left)
            .saturating_add(1)
            .min(buffer.len() as u64) as usize;
        let read = self.inner.read(&mut buffer[..probe_len])?;
        if read == 0 {
            return Ok(0);
        }
        if read as u64 > archive_left {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive decompressed data exceeds {} bytes",
                    self.archive_limit
                ),
            ));
        }
        if read as u64 > entry_left {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "ZIP entry decompressed data exceeds {} bytes",
                    self.entry_limit
                ),
            ));
        }
        *self.archive_bytes += read as u64;
        self.entry_bytes += read as u64;
        self.check_bytes(&buffer[..read])?;
        Ok(read)
    }
}

fn normalize_header(bytes: &[u8]) -> String {
    let text = decode_text(bytes);
    let mut normalized = String::with_capacity(text.len());
    for ch in text.chars() {
        for value in ch.to_uppercase() {
            match value {
                'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => normalized.push('A'),
                'Ç' => normalized.push('C'),
                'È' | 'É' | 'Ê' | 'Ë' => normalized.push('E'),
                'Ì' | 'Í' | 'Î' | 'Ï' => normalized.push('I'),
                'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' => normalized.push('O'),
                'Ù' | 'Ú' | 'Û' | 'Ü' => normalized.push('U'),
                '²' => normalized.push('2'),
                value if value.is_ascii_alphanumeric() => normalized.push(value),
                _ => {}
            }
        }
    }
    normalized
}

fn is_station_csv(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with(".CSV") && upper.contains("INMET_")
}

fn station_filename_matches(name: &str, selected: &HashSet<String>) -> bool {
    let upper = name.to_ascii_uppercase();
    selected
        .iter()
        .any(|code| upper.contains(&format!("_{}_", code.to_ascii_uppercase())))
}

fn map_variable_header(header: &[u8]) -> Option<usize> {
    let header = normalize_header(header);
    let starts = |value: &str| header.starts_with(value);
    let has = |value: &str| header.contains(value);
    if starts("PRECIPITACAO") && has("TOTAL") {
        Some(0)
    } else if starts("PRESSAOATMOSFERICA") && has("AONIVELDAESTACAO") {
        Some(1)
    } else if starts("PRESSAOATMOSFERICA") && has("MAX") {
        Some(2)
    } else if starts("PRESSAOATMOSFERICA") && has("MIN") {
        Some(3)
    } else if starts("RADIACAOGLOBAL") {
        Some(4)
    } else if starts("TEMPERATURADOARBULBOSECO") {
        Some(5)
    } else if starts("TEMPERATURADOPONTODEORVALHO") {
        Some(6)
    } else if starts("TEMPERATURAMAXIMA") {
        Some(7)
    } else if starts("TEMPERATURAMINIMA") {
        Some(8)
    } else if starts("TEMPERATURAORVALHOMAX") {
        Some(9)
    } else if starts("TEMPERATURAORVALHOMIN") {
        Some(10)
    } else if starts("UMIDADERELMAX") {
        Some(11)
    } else if starts("UMIDADERELMIN") {
        Some(12)
    } else if starts("UMIDADERELATIVADOAR") {
        Some(13)
    } else if starts("VENTO") && has("DIRECAO") {
        Some(14)
    } else if starts("VENTO") && has("RAJADAMAXIMA") {
        Some(15)
    } else if starts("VENTO") && has("VELOCIDADE") {
        Some(16)
    } else {
        None
    }
}

fn source_unit_for(variable_index: usize, header: &[u8]) -> &'static str {
    if (1..=3).contains(&variable_index) {
        let normalized = normalize_header(header);
        if normalized.ends_with("MB") {
            return "mB";
        }
        if normalized.ends_with("HPA") {
            return "hPa";
        }
    }
    VARIABLES[variable_index].unit
}

fn validate_utc_hour_header(header: &[u8]) -> Result<()> {
    let normalized = normalize_header(header);
    ensure!(
        normalized.starts_with("HORA") && normalized.contains("UTC"),
        "INMET observation hour header must explicitly identify UTC"
    );
    Ok(())
}

pub fn parse_numeric_text(value: &str) -> Result<f64> {
    let normalized = value.trim().replace(',', ".");
    ensure!(!normalized.is_empty(), "empty number");
    ensure!(
        !(normalized.contains('.') && normalized.contains(',')),
        "ambiguous decimal separators"
    );
    let number: f64 = normalized
        .parse()
        .with_context(|| format!("invalid number {value:?}"))?;
    ensure!(number.is_finite(), "non-finite number {value:?}");
    Ok(number)
}

fn parse_value(value: &[u8]) -> Result<(Option<f64>, String)> {
    let raw = decode_text(value).trim().to_owned();
    let parsed = if raw.is_empty() || raw == "-9999" {
        None
    } else {
        Some(parse_numeric_text(&raw)?)
    };
    Ok((parsed, raw))
}

fn parse_source_date(date: &[u8], hour: &[u8]) -> Result<(NaiveDate, String, String)> {
    let date_text = decode_text(date).trim().to_owned();
    let hour_text = decode_text(hour).trim().to_owned();
    let date = NaiveDate::parse_from_str(&date_text, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(&date_text, "%Y/%m/%d"))
        .with_context(|| format!("invalid source date {date_text:?}"))?;
    let time = NaiveTime::parse_from_str(&hour_text, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(&hour_text, "%H%M UTC"))
        .or_else(|_| NaiveTime::parse_from_str(&hour_text, "%H%M"))
        .with_context(|| format!("invalid UTC source hour {hour_text:?}"))?;
    let datetime = NaiveDateTime::new(date, time);
    Ok((
        date,
        datetime.format("%Y-%m-%dT%H:%M:00Z").to_string(),
        format!("{date_text} {hour_text}"),
    ))
}

pub fn parse_csv(
    reader: impl Read,
    name: &str,
    selected_stations: Option<&HashSet<String>>,
    range: DateRange,
) -> Result<Vec<Batch>> {
    let mut decompressed = 0;
    let archive_decompressed = &mut decompressed;
    let bounded_reader = BoundedCsvReader::new(reader, archive_decompressed);
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .has_headers(false)
        .flexible(true)
        .from_reader(bounded_reader);
    let mut record = csv::ByteRecord::new();
    let mut station = Station {
        provider: "inmet".into(),
        code: String::new(),
        name: None,
        municipality: None,
        region: None,
        uf: None,
        latitude: None,
        longitude: None,
        elevation_m: None,
        founded_on: None,
    };
    let mut headers = None;
    while csv.read_byte_record(&mut record)? {
        let Some(key) = record.get(0) else {
            continue;
        };
        let normalized = normalize_header(key);
        if normalized == "DATA" || normalized.starts_with("DATAYYYYMMDD") {
            headers = Some(record.clone());
            break;
        }
        let value = record
            .get(1)
            .map(decode_text)
            .unwrap_or_default()
            .trim()
            .to_owned();
        apply_metadata(&mut station, &normalized, value);
    }
    ensure!(
        !station.code.is_empty(),
        "station metadata has no CODIGO (WMO) field"
    );
    if let Some(selected) = selected_stations {
        ensure!(
            selected.contains(&station.code),
            "file name {name} matched a requested station, but metadata names {}",
            station.code
        );
    }
    let headers = headers.context("no DATA/HORA observation header found")?;
    ensure!(
        headers.len() <= MAX_HEADER_COLUMNS,
        "header has too many columns ({})",
        headers.len()
    );
    let header_fields = headers
        .iter()
        .map(|field| field.to_vec())
        .collect::<Vec<_>>();
    ensure!(
        header_fields.len() >= 3,
        "observation header has no variables"
    );
    ensure!(
        normalize_header(&header_fields[0]).starts_with("DATA"),
        "first observation column is not DATA"
    );
    validate_utc_hour_header(&header_fields[1])?;

    let mut header_map = Vec::<(usize, usize, &'static str)>::new();
    let mut seen = HashSet::new();
    for (column, header) in header_fields.iter().enumerate().skip(2) {
        if header.is_empty() {
            continue;
        }
        let variable = map_variable_header(header).with_context(|| {
            format!("unmapped INMET automatic observation column {:?}; add a verified mapping before importing", decode_text(header))
        })?;
        ensure!(
            seen.insert(variable),
            "duplicate column mapping for {}",
            VARIABLES[variable].code
        );
        header_map.push((column, variable, source_unit_for(variable, header)));
    }
    ensure!(
        seen.len() == VARIABLES.len(),
        "INMET CSV header maps {} of {} known observation variables",
        seen.len(),
        VARIABLES.len()
    );
    let required_field_count = header_fields
        .iter()
        .rposition(|field| !field.is_empty())
        .map_or(0, |column| column + 1);

    let mut builders = Vec::new();
    for (column, index, unit) in &header_map {
        let v = VARIABLES[*index];
        let mut builder = SeriesBuilder::new(
            &format!("inmet/automatic/{}/{}", station.code, v.code),
            "inmet",
            "automatic",
            &station.code,
            v.code,
            v.unit,
            v.statistic,
            crate::store::TimeBasis::OffsetTimestamps,
        );
        // mB and hPa are identical pressure units; only their spelling is canonicalized.
        builder
            .dataset
            .attributes
            .insert("source_units".into(), (*unit).into());
        builder
            .dataset
            .attributes
            .insert("interval".into(), v.interval.into());
        builder
            .dataset
            .attributes
            .insert("long_name".into(), v.description.into());
        builder
            .dataset
            .attributes
            .insert("cadence_seconds".into(), "3600".into());
        builder.dataset.station = Some(station.clone());

        builders.push((*column, builder));
    }
    let mut rows = 0;
    while csv.read_byte_record(&mut record)? {
        if record.iter().all(|field| field.is_empty()) {
            continue;
        }
        ensure!(
            record.len() >= required_field_count,
            "row {} has {} fields; expected at least {required_field_count} in {name}",
            rows + 1,
            record.len()
        );
        for (column, value) in record.iter().enumerate().take(header_fields.len()) {
            ensure!(
                !header_fields[column].is_empty() || value.is_empty(),
                "row {} has unexpected nonempty data in blank header column {} in {name}",
                rows + 1,
                column + 1
            );
        }
        if record.len() > header_fields.len() {
            ensure!(
                record
                    .iter()
                    .skip(header_fields.len())
                    .all(|field| field.is_empty()),
                "row {} has unexpected nonempty fields beyond the header in {name}",
                rows + 1
            );
        }
        if record.get(0).is_none_or(|value| value.is_empty()) {
            bail!("row {} has no observation date in {name}", rows + 1);
        }

        let (date, time, _) = parse_source_date(
            record.get(0).unwrap(),
            record.get(1).context("missing UTC hour")?,
        )?;
        rows += 1;
        if !range.contains(date) {
            continue;
        }
        for (column, builder) in &mut builders {
            builder.push(
                &time,
                parse_value(record.get(*column).context("short INMET row")?)?.0,
            )?;
        }
    }
    builders
        .into_iter()
        .filter(|(_, b)| !b.is_empty())
        .map(|(_, b)| b.finish())
        .collect()
}
pub fn parse_zip(
    reader: impl Read + std::io::Seek,
    stations: Option<&HashSet<String>>,
    range: DateRange,
    mut emit: impl FnMut(Batch) -> Result<()>,
) -> Result<HashSet<String>> {
    let mut archive = zip::ZipArchive::new(reader)?;
    ensure!(archive.len() <= 50_000, "too many INMET ZIP entries");
    let mut total = 0;
    let mut found = HashSet::new();
    let mut source_files = 0;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.is_dir() || !is_station_csv(entry.name()) {
            continue;
        }
        source_files += 1;
        if let Some(stations) = stations
            && !station_filename_matches(entry.name(), stations)
        {
            continue;
        }
        total += entry.size();
        ensure!(
            entry.size() <= MAX_ENTRY_BYTES && total <= MAX_ARCHIVE_DECOMPRESSED_BYTES,
            "INMET ZIP exceeds decompression limits"
        );
        let name = entry.name().to_owned();
        let batches = parse_csv(entry, &name, stations, range)?;
        if let Some(stations) = stations {
            for station in stations {
                if station_filename_matches(&name, &HashSet::from([station.clone()])) {
                    found.insert(station.clone());
                }
            }
        }
        for batch in batches {
            if let Some(station) = &batch.dataset.station {
                found.insert(station.code.clone());
            }
            emit(batch)?;
        }
    }
    ensure!(
        source_files > 0,
        "INMET archive contains no station CSV files"
    );
    Ok(found)
}

pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let stations = (!request.stations.is_empty())
        .then(|| request.stations.iter().cloned().collect::<HashSet<_>>());
    if path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
    {
        let found = parse_zip(
            File::open(path)?,
            stations.as_ref(),
            request.range,
            &mut *emit,
        )?;
        if let Some(stations) = stations {
            for station in stations {
                ensure!(
                    found.contains(&station),
                    "INMET archive has no CSV for {station}"
                );
            }
        }
    } else {
        for batch in parse_csv(
            File::open(path)?,
            &path.to_string_lossy(),
            stations.as_ref(),
            request.range,
        )? {
            emit(batch)?;
        }
    }

    Ok(Vec::new())
}

pub(crate) fn fetch(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()?;
    let stations = (!request.stations.is_empty())
        .then(|| request.stations.iter().cloned().collect::<HashSet<_>>());
    let mut found = HashSet::new();
    for year in request.range.start.year()..=request.range.end.year() {
        ensure!(year >= 2000, "INMET automatic archives start in 2000");
        let mut file = tempfile::NamedTempFile::new_in(path)?;
        let response = client
            .get(format!(
                "https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip"
            ))
            .send()
            .map_err(|e| e.without_url())?
            .error_for_status()
            .map_err(|e| e.without_url())?;
        let bytes = std::io::copy(&mut response.take(4 * 1024 * 1024 * 1024 + 1), &mut file)?;
        ensure!(
            bytes <= 4 * 1024 * 1024 * 1024,
            "INMET archive exceeds download limit"
        );
        file.rewind()?;
        found.extend(parse_zip(
            file.as_file_mut(),
            stations.as_ref(),
            request.range,
            &mut *emit,
        )?);
    }
    if let Some(stations) = stations {
        for station in stations {
            ensure!(
                found.contains(&station),
                "INMET archives have no CSV for {station}"
            );
        }
    }

    Ok(Vec::new())
}

pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    request.reject_source_timezone()?;
    request.variables(&VARIABLES.iter().map(|v| v.code).collect::<Vec<_>>())
}

fn apply_metadata(station: &mut Station, key: &str, value: String) {
    if key.contains("CODIGO") || key.contains("WMO") {
        station.code = value;
    } else if key.starts_with("ESTAC") {
        station.name = nonempty(value);
    } else if key.starts_with("REGIAO") {
        station.region = nonempty(value);
    } else if key == "UF" {
        station.uf = nonempty(value);
    } else if key.starts_with("LATITUDE") {
        station.latitude = parse_metadata_number(&value);
    } else if key.starts_with("LONGITUDE") {
        station.longitude = parse_metadata_number(&value);
    } else if key.starts_with("ALTITUDE") {
        station.elevation_m = parse_metadata_number(&value);
    } else if key.starts_with("DATADEFUNDACAO") {
        station.founded_on = nonempty(value);
    }
}
fn catalog_header(reader: impl Read) -> Result<Station> {
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .has_headers(false)
        .flexible(true)
        .from_reader(reader.take(MAX_CSV_RECORD_BYTES as u64));
    let mut station = Station::new("inmet", "");
    for record in csv.byte_records() {
        let record = record?;
        let key = record.get(0).map(normalize_header).unwrap_or_default();
        if key.starts_with("DATA") && !key.starts_with("DATADEFUNDACAO") {
            break;
        }
        let value = record
            .get(1)
            .map(decode_text)
            .unwrap_or_default()
            .trim()
            .to_owned();
        apply_metadata(&mut station, &key, value);
    }
    ensure!(!station.code.is_empty(), "INMET header has no station code");
    Ok(station)
}
fn retained_year(year: i32, path: &std::path::Path, reuse: bool) -> Result<std::path::PathBuf> {
    ensure!(year >= 2000, "INMET automatic archives start in 2000");
    let file = path.join("inmet").join(format!("{year}.zip"));
    crate::acquisition::bulk::download(
        &format!("https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip"),
        &file,
        reuse,
        4 * 1024 * 1024 * 1024,
    )?;
    Ok(file)
}
fn entry(station: Station) -> crate::acquisition::CatalogEntry {
    crate::acquisition::CatalogEntry {
        station,
        catalog_id: None,
        network: Some("automatic".into()),
        cadence_seconds: Some(3600),
        first: None,
        last: None,
    }
}
pub(crate) fn discover(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    options: &crate::acquisition::AcquisitionOptions,
) -> Result<Vec<crate::acquisition::CatalogEntry>> {
    let mut stations = std::collections::BTreeMap::new();
    for year in request.range.start.year()..=request.range.end.year() {
        let file = retained_year(year, path, options.reuse_downloads)?;
        let mut zip = zip::ZipArchive::new(File::open(file)?)?;
        ensure!(zip.len() <= 50_000, "too many INMET ZIP entries");
        for i in 0..zip.len() {
            let member = zip.by_index(i)?;
            if member.is_dir() || !is_station_csv(member.name()) {
                continue;
            }
            let station = catalog_header(member)?;
            stations.insert(station.code.clone(), entry(station));
        }
    }
    Ok(stations.into_values().collect())
}
pub(crate) fn bulk(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    file: Option<&std::path::Path>,
) -> Result<()> {
    let request = intake.request;
    validate(request)?;
    let files = if let Some(file) = file {
        vec![file.to_path_buf()]
    } else {
        (request.range.start.year()..=request.range.end.year())
            .map(|year| retained_year(year, intake.downloads, intake.options.reuse_downloads))
            .collect::<Result<Vec<_>>>()?
    };
    let mut found = HashSet::new();
    for file in files {
        if file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            let mut zip = zip::ZipArchive::new(File::open(&file)?)?;
            ensure!(zip.len() <= 50_000, "too many INMET ZIP entries");
            let mut bytes = 0;
            for i in 0..zip.len() {
                let member = zip.by_index(i)?;
                if member.is_dir() || !is_station_csv(member.name()) {
                    continue;
                }
                bytes += member.size();
                ensure!(
                    member.size() <= MAX_ENTRY_BYTES && bytes <= MAX_ARCHIVE_DECOMPRESSED_BYTES,
                    "INMET ZIP exceeds decompression limits"
                );
                let name = member.name().to_owned();
                if !request.stations.is_empty()
                    && !station_filename_matches(&name, &request.stations.iter().cloned().collect())
                {
                    continue;
                }
                let station = catalog_header(member)?;
                found.insert(station.code.clone());
                if !intake.options.filter.matches_station(&station) {
                    intake.issue(
                        Some(&station.code),
                        None,
                        request.range,
                        "excluded",
                        "station state does not match selection",
                    )?;
                    continue;
                }
                intake.unit(Some(&station.code), request.range, |emit| {
                    for batch in parse_csv(
                        zip.by_index(i)?,
                        &name,
                        Some(&HashSet::from([station.code.clone()])),
                        request.range,
                    )? {
                        emit(batch)?;
                    }
                    Ok(())
                })?;
            }
        } else {
            let station = catalog_header(File::open(&file)?)?;
            found.insert(station.code.clone());
            if !request.stations.is_empty() && !request.stations.contains(&station.code) {
                continue;
            }
            intake.unit(Some(&station.code), request.range, |emit| {
                for b in parse_csv(
                    File::open(&file)?,
                    &file.to_string_lossy(),
                    None,
                    request.range,
                )? {
                    emit(b)?;
                }
                Ok(())
            })?;
        }
    }
    for code in &request.stations {
        if !found.contains(code) {
            intake.issue(
                Some(code),
                None,
                request.range,
                "failed",
                "station absent from selected INMET inputs",
            )?;
        }
    }
    Ok(())
}

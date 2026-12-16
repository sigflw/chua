//! Public HidroWeb telemetry catalog and native JSON measurements.
use crate::acquisition::options::StationOption;
pub(crate) const STATION_OPTIONS: &[StationOption] = &[
    StationOption::State,
    StationOption::Cadence,
    StationOption::CatalogId,
];
use super::hidroweb;
use crate::acquisition::{
    Batch, DateRange, SeriesBuilder,
    providers::ana::hidroweb::{PortalConfig, RequestRateLimiter, fetch_public_authenticated_json},
};
use crate::store::Station;
use anyhow::{Context, Result, ensure};
use chrono::Days;
use reqwest::{Url, blocking::Client};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
const CATALOG_PAGE_SIZE: usize = 100;
const MAX_CATALOG_PAGES: usize = 1000;
const MAX_CATALOG_STATIONS: usize = 100_000;
#[derive(Clone, Debug)]
pub(crate) struct CatalogStation {
    pub(crate) id: String,
    pub(crate) code: String,
    station: Station,
    first: Option<String>,
    last: Option<String>,
}
impl CatalogStation {
    pub(crate) fn describe(&self, batch: &mut Batch) {
        batch.dataset.station = Some(self.station.clone());
    }
}

struct CatalogPage<'a> {
    content: &'a [Value],
    total: u64,
    total_pages: u64,
    last: bool,
}

pub(crate) fn catalog_stations(
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    api: &str,
    public_code: Option<&str>,
) -> Result<Vec<CatalogStation>> {
    let mut stations = Vec::new();
    let mut ids = HashSet::new();
    let mut expected_total = None;
    let mut expected_pages = None;
    for page in 0..MAX_CATALOG_PAGES {
        let mut url = Url::parse(api)?.join("estacaotelemetrica")?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(code) = public_code {
                query.append_pair("id", code);
            }
            query
                .append_pair("page", &page.to_string())
                .append_pair("size", &CATALOG_PAGE_SIZE.to_string());
        }
        let body = fetch_public_authenticated_json(
            client,
            portal,
            request_id,
            limiter,
            url.as_str(),
            4 * 1024 * 1024,
            "loading ANA's public telemetry-station catalog",
        )?;
        let response: Value =
            serde_json::from_slice(&body).context("ANA telemetry catalog returned invalid JSON")?;
        let parsed = parse_catalog_page(&response, page, CATALOG_PAGE_SIZE)?;
        ensure!(
            expected_total.is_none_or(|value| value == parsed.total),
            "ANA telemetry catalog changed while pages were being read"
        );
        ensure!(
            expected_pages.is_none_or(|value| value == parsed.total_pages),
            "ANA telemetry catalog page count changed while pages were being read"
        );
        expected_total = Some(parsed.total);
        expected_pages = Some(parsed.total_pages);
        for entry in parsed.content {
            let station = parse_catalog_station(entry)?;
            let station = if let Some(code) = public_code {
                station_for_requested_code(station, code)?
            } else {
                station
            };
            ensure!(
                ids.insert(station.id.clone()),
                "ANA telemetry catalog contains a duplicate internal station ID"
            );
            stations.push(station);
        }
        if parsed.last {
            break;
        }
    }
    ensure!(
        expected_total.is_some_and(|total| stations.len() as u64 == total),
        "ANA telemetry catalog ended before all declared stations were read"
    );
    ensure!(
        public_code.is_some() || !stations.is_empty(),
        "ANA telemetry catalog is empty"
    );
    Ok(stations)
}

fn station_for_requested_code(
    mut station: CatalogStation,
    requested_code: &str,
) -> Result<CatalogStation> {
    ensure!(
        public_station_codes_match(&station.code, requested_code),
        "ANA telemetry station lookup for public code {requested_code} returned public code {}",
        station.code
    );
    station.code = requested_code.to_owned();
    station.station.code = requested_code.to_owned();
    Ok(station)
}

fn public_station_codes_match(left: &str, right: &str) -> bool {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    left == right || (left.is_empty() && right.is_empty())
}

fn parse_catalog_page(value: &Value, page: usize, page_size: usize) -> Result<CatalogPage<'_>> {
    let object = value
        .as_object()
        .context("ANA telemetry catalog response is not a paginated object")?;
    let content = object
        .get("content")
        .and_then(Value::as_array)
        .context("ANA telemetry catalog page has no content array")?;
    let number = page_field(object, "number")?;
    let size = page_field(object, "size")?;
    let number_of_elements = page_field(object, "numberOfElements")?;
    let total = page_field(object, "totalElements")?;
    let total_pages = page_field(object, "totalPages")?;
    let last = object
        .get("last")
        .and_then(Value::as_bool)
        .context("ANA telemetry catalog last-page flag is missing")?;
    ensure!(
        number == page as u64,
        "ANA telemetry catalog returned an unexpected page number"
    );
    ensure!(
        size == page_size as u64,
        "ANA telemetry catalog changed its page size"
    );
    ensure!(
        content.len() as u64 == number_of_elements,
        "ANA telemetry catalog page count does not match its content"
    );
    ensure!(
        total <= MAX_CATALOG_STATIONS as u64,
        "ANA telemetry catalog exceeds the configured station-count limit"
    );
    let pages = total.div_ceil(page_size as u64);
    ensure!(
        total_pages == pages && total_pages <= MAX_CATALOG_PAGES as u64,
        "ANA telemetry catalog page count is inconsistent or exceeds its limit"
    );
    ensure!(
        last == (total_pages == 0 || page as u64 + 1 == total_pages),
        "ANA telemetry catalog last-page flag is inconsistent"
    );
    Ok(CatalogPage {
        content,
        total,
        total_pages,
        last,
    })
}

fn page_field(object: &serde_json::Map<String, Value>, name: &str) -> Result<u64> {
    object
        .get(name)
        .and_then(Value::as_u64)
        .with_context(|| format!("ANA telemetry catalog {name} is missing or invalid"))
}

fn parse_catalog_station(value: &Value) -> Result<CatalogStation> {
    let object = value
        .as_object()
        .context("ANA telemetry catalog item is not an object")?;
    let id = digit_string(object.get("id"), "internal station ID")?;
    let code = digit_string(object.get("codigoEstacao"), "public station code")?;
    let latitude = finite_number(object.get("latitude"), "station latitude")?;
    let longitude = finite_number(object.get("longitude"), "station longitude")?;
    let elevation_m = finite_number(object.get("altitude"), "station elevation")?;
    Ok(CatalogStation {
        id,
        code: code.clone(),
        first: text_field(object, "menorDataPeriodo"),
        last: text_field(object, "maiorDataPeriodo"),
        station: Station {
            provider: "ana".into(),
            code,
            name: text_field(object, "nome"),
            municipality: text_field(object, "nomeMunicipio"),
            uf: text_field(object, "nomeEstado"),
            latitude,
            longitude,
            elevation_m,
            ..Default::default()
        },
    })
}

fn digit_string(value: Option<&Value>, label: &str) -> Result<String> {
    let text = value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            value
                .and_then(Value::as_u64)
                .map(|number| number.to_string())
        })
        .with_context(|| format!("ANA telemetry catalog {label} is missing or invalid"))?;
    ensure!(
        !text.is_empty() && text.len() <= 20 && text.bytes().all(|byte| byte.is_ascii_digit()),
        "ANA telemetry catalog contains an invalid {label}"
    );
    Ok(text)
}

fn finite_number(value: Option<&Value>, label: &str) -> Result<Option<f64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let number = value
        .as_f64()
        .with_context(|| format!("ANA telemetry catalog contains an invalid {label}"))?;
    ensure!(
        number.is_finite(),
        "ANA telemetry catalog contains a non-finite {label}"
    );
    Ok(Some(number))
}

fn text_field(object: &serde_json::Map<String, Value>, name: &str) -> Option<String> {
    object
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Parse measurements for a known public station and its separate internal catalog ID.
pub fn parse(
    bytes: &[u8],
    station: &str,
    internal_id: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<Vec<Batch>> {
    let response: Value = serde_json::from_slice(bytes)?;
    let records = response
        .as_array()
        .context("ANA telemetry response is not a station array")?;
    ensure!(
        records.len() == 1,
        "ANA telemetry response must name exactly one station"
    );
    let object = records[0]
        .as_object()
        .context("invalid ANA station result")?;
    ensure!(
        digit_string(object.get("id"), "station ID")? == internal_id,
        "ANA response station ID differs from catalog"
    );
    ensure!(
        public_station_codes_match(
            &digit_string(object.get("codigoEstacao"), "station code")?,
            station
        ),
        "ANA response station code differs from request"
    );
    let measurements = object
        .get("medicoes")
        .and_then(Value::as_array)
        .context("ANA response has no medicoes array")?;
    let mut groups = BTreeMap::new();
    for m in measurements {
        let m = m.as_object().context("invalid ANA measurement")?;
        for key in m.keys() {
            ensure!(
                [
                    "id",
                    "horChuva",
                    "horQChuva",
                    "horNivelAdotado",
                    "horQNivelAdotado",
                    "horVazao",
                    "horQVazao"
                ]
                .contains(&key.as_str()),
                "unknown ANA measurement field {key}"
            );
        }
        let identity = m
            .get("id")
            .and_then(Value::as_object)
            .context("missing ANA measurement identity")?;
        ensure!(
            identity
                .keys()
                .all(|key| ["horEstacao", "horDataHora"].contains(&key.as_str())),
            "unknown ANA measurement identity field"
        );
        ensure!(
            digit_string(identity.get("horEstacao"), "measurement station ID")? == internal_id,
            "ANA measurement station ID differs from catalog"
        );
        let time = identity
            .get("horDataHora")
            .and_then(Value::as_str)
            .context("missing ANA source timestamp")?;
        let date = chrono::NaiveDate::parse_from_str(
            time.get(..10).context("short ANA time")?,
            "%Y-%m-%d",
        )?;
        if !range.contains(date) {
            continue;
        }
        let basis = crate::store::TimeBasis::from_label(time, source_timezone)?;
        for (field, quality, variable, units) in [
            ("horChuva", "horQChuva", "precipitation", "mm"),
            ("horNivelAdotado", "horQNivelAdotado", "water_level", "cm"),
            ("horVazao", "horQVazao", "discharge", "m3/s"),
        ] {
            ensure!(
                m.contains_key(quality),
                "missing ANA quality field {quality}"
            );
            let raw = m
                .get(field)
                .with_context(|| format!("missing ANA value {field}"))?;
            let value = if raw.is_null() {
                None
            } else {
                Some(
                    raw.as_f64()
                        .context("ANA measurement is not numeric or null")?,
                )
            };
            let builder = groups.entry(variable).or_insert_with(|| {
                SeriesBuilder::new(
                    &format!("ana/telemetry-json/{station}/{variable}"),
                    "ana",
                    "telemetry-json",
                    station,
                    variable,
                    units,
                    "as_published",
                    basis.clone(),
                )
            });
            builder.push(time, value)?;
        }
    }
    groups.into_values().map(SeriesBuilder::finish).collect()
}

pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let id = value
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.get("id"))
        .context("ANA file has no internal station ID")?;
    let id = id
        .as_str()
        .map(str::to_owned)
        .or_else(|| id.as_u64().map(|v| v.to_string()))
        .context("invalid internal ID")?;
    for batch in parse(
        &bytes,
        request.station()?,
        &id,
        request.range,
        request.source_timezone.as_ref(),
    )? {
        emit(batch)?;
    }

    Ok(Vec::new())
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

    let mut stations = Vec::new();
    if request.stations.is_empty() {
        stations = catalog_stations(&client, &portal, "fetch", &mut limiter, API, None)?;
    } else {
        for code in &request.stations {
            let found = catalog_stations(&client, &portal, "fetch", &mut limiter, API, Some(code))?;
            ensure!(
                found.len() == 1,
                "ANA telemetry station {code} was not uniquely found"
            );
            stations.extend(found);
        }
    }
    for station in stations {
        for range in crate::acquisition::common::windows::windows(request.range, 365) {
            let start = range.start.pred_opt().context("date overflow")?;
            let end = range
                .end
                .checked_add_days(Days::new(2))
                .context("date overflow")?;
            let mut url = reqwest::Url::parse(API)?.join("documento/gerarTelemetricas")?;
            url.query_pairs_mut()
                .append_pair("codigosEstacoes", &station.id)
                .append_pair("tipoArquivo", "3")
                .append_pair("periodoInicial", &format!("{start}T00:00:00.000Z"))
                .append_pair("periodoFinal", &format!("{end}T00:00:00.000Z"));
            let bytes = fetch_public_authenticated_json(
                &client,
                &portal,
                "fetch",
                &mut limiter,
                url.as_str(),
                64 * 1024 * 1024,
                "downloading ANA telemetry",
            )?;
            for mut batch in parse(
                &bytes,
                &station.code,
                &station.id,
                range,
                request.source_timezone.as_ref(),
            )? {
                station.describe(&mut batch);
                emit(batch)?;
            }
        }
    }

    Ok(Vec::new())
}

pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    super::validate_stations(request)?;
    request.variables(&["precipitation", "water_level", "discharge"])
}

fn entry(s: &CatalogStation) -> crate::acquisition::CatalogEntry {
    crate::acquisition::CatalogEntry {
        station: s.station.clone(),
        catalog_id: Some(s.id.clone()),
        network: None,
        cadence_seconds: None,
        first: s.first.clone(),
        last: s.last.clone(),
    }
}
fn selected_catalog(
    client: &Client,
    portal: &PortalConfig,
    limiter: &mut RequestRateLimiter,
    request: &crate::acquisition::Request,
) -> Result<Vec<CatalogStation>> {
    if request.stations.is_empty() {
        return catalog_stations(client, portal, "catalog", limiter, API, None);
    }
    let mut stations = Vec::new();
    for code in &request.stations {
        stations.extend(catalog_stations(
            client,
            portal,
            "catalog",
            limiter,
            API,
            Some(code),
        )?);
    }
    Ok(stations)
}
pub(crate) fn discover(
    request: &crate::acquisition::Request,
    _path: &std::path::Path,
    _options: &crate::acquisition::AcquisitionOptions,
) -> Result<Vec<crate::acquisition::CatalogEntry>> {
    let client = hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, "catalog", &mut limiter)?;
    Ok(selected_catalog(&client, &portal, &mut limiter, request)?
        .iter()
        .map(entry)
        .collect())
}
fn retain_json(path: &std::path::Path, body: &[u8]) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(body)?;
    tmp.persist(path)?;
    Ok(())
}
pub(crate) fn bulk(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    file: Option<&std::path::Path>,
) -> Result<()> {
    let request = intake.request;
    validate(request)?;
    if let Some(file) = file {
        ensure!(
            std::fs::metadata(file)?.len() <= 64 * 1024 * 1024,
            "ANA import exceeds 64 MiB; split the source export"
        );
        let value: Value = serde_json::from_slice(&std::fs::read(file)?)?;
        let records = value
            .as_array()
            .context("ANA import must be a station array")?;
        let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for record in records {
            let code = digit_string(record.get("codigoEstacao"), "public station code")?;
            let id = digit_string(record.get("id"), "internal station ID")?;
            if !request.stations.is_empty()
                && !request
                    .stations
                    .iter()
                    .any(|c| public_station_codes_match(c, &code))
            {
                continue;
            }
            if !intake.options.filter.catalog_ids.is_empty()
                && !intake.options.filter.catalog_ids.contains(&id)
            {
                continue;
            }
            groups.entry(code).or_default().push(record);
        }
        for (code, group) in groups {
            if group.len() != 1 {
                intake.issue(
                    Some(&code),
                    None,
                    request.range,
                    "failed",
                    "ambiguous duplicate ANA public code; select one --catalog-ids entry",
                )?;
                continue;
            }
            let record = group[0];
            let internal = digit_string(record.get("id"), "internal station ID")?;
            let requested = request
                .stations
                .iter()
                .find(|c| public_station_codes_match(c, &code))
                .unwrap_or(&code)
                .clone();
            let bytes = serde_json::to_vec(&vec![record])?;
            // Native exports with administrative metadata can be filtered offline.
            // Unknown metadata is reported/excluded rather than geographically guessed.
            let metadata = if record.get("nomeEstado").is_some() {
                let mut station = parse_catalog_station(record)?.station;
                station.code = requested.clone();
                Some(station)
            } else {
                None
            };
            if !intake.options.filter.states.is_empty() && metadata.is_none() {
                intake.issue(Some(&requested),None,request.range,"excluded","ANA input has no state metadata; use live discovery or import without a state filter")?;
                continue;
            }
            intake.unit(Some(&requested), request.range, |emit| {
                for mut b in parse(
                    &bytes,
                    &requested,
                    &internal,
                    request.range,
                    request.source_timezone.as_ref(),
                )? {
                    if let Some(m) = &metadata {
                        b.dataset.station = Some(m.clone());
                    }
                    emit(b)?;
                }
                Ok(())
            })?;
        }
        return Ok(());
    }
    let client = hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, "bulk", &mut limiter)?;
    let catalog = selected_catalog(&client, &portal, &mut limiter, request)?;
    let mut by_code: BTreeMap<String, Vec<CatalogStation>> = BTreeMap::new();
    for s in catalog {
        if !intake.options.filter.matches_catalog(&entry(&s)) {
            continue;
        }
        if s.first.as_ref().is_some_and(|d| {
            d.get(..10)
                .is_some_and(|d| d > request.range.end.to_string().as_str())
        }) || s.last.as_ref().is_some_and(|d| {
            d.get(..10)
                .is_some_and(|d| d < request.range.start.to_string().as_str())
        }) {
            continue;
        }
        by_code.entry(s.code.clone()).or_default().push(s);
    }
    let mut selected = Vec::new();
    for (code, mut records) in by_code {
        if records.len() != 1 {
            intake.issue(
                Some(&code),
                None,
                request.range,
                "failed",
                "ambiguous ANA public code; select exactly one --catalog-ids entry",
            )?;
        } else {
            selected.push(records.remove(0));
        }
    }
    for code in &request.stations {
        if !selected
            .iter()
            .any(|s| public_station_codes_match(code, &s.code))
        {
            intake.issue(
                Some(code),
                None,
                request.range,
                "excluded",
                "station not found or not eligible for the selected catalog filters",
            )?;
        }
    }
    for range in crate::acquisition::common::windows::windows(request.range, 365) {
        for stations in selected.chunks(10) {
            bulk_window(intake, &client, &portal, &mut limiter, stations, range, API)?;
        }
    }
    Ok(())
}
fn bulk_window(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    client: &Client,
    portal: &PortalConfig,
    limiter: &mut RequestRateLimiter,
    stations: &[CatalogStation],
    range: DateRange,
    api: &str,
) -> Result<()> {
    let mut missing = Vec::new();
    for station in stations {
        let path = intake
            .downloads
            .join("ana-hidroweb")
            .join(&station.id)
            .join(format!("{}--{}.json", range.start, range.end));
        if intake.options.reuse_downloads && path.is_file() {
            emit_retained(intake, station, range, &std::fs::read(path)?)?;
        } else {
            missing.push(station.clone());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let result = (|| -> Result<Vec<Value>> {
        let mut url = reqwest::Url::parse(api)?.join("documento/gerarTelemetricas")?;
        let start = range.start.pred_opt().context("date overflow")?;
        let end = range
            .end
            .checked_add_days(Days::new(2))
            .context("date overflow")?;
        url.query_pairs_mut()
            .append_pair(
                "codigosEstacoes",
                &missing
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .append_pair("tipoArquivo", "3")
            .append_pair("periodoInicial", &format!("{start}T00:00:00.000Z"))
            .append_pair("periodoFinal", &format!("{end}T00:00:00.000Z"));
        let body = fetch_public_authenticated_json(
            client,
            portal,
            "bulk",
            limiter,
            url.as_str(),
            64 * 1024 * 1024,
            "downloading ANA bulk telemetry",
        )?;
        let response: Value =
            serde_json::from_slice(&body).context("ANA bulk export is invalid JSON")?;
        Ok(response
            .as_array()
            .context("ANA bulk export is not a station array")?
            .clone())
    })();
    let records = match result {
        Ok(records) => records,
        Err(e) => {
            // Authorization/configuration failures cannot be repaired by splitting.
            let message = format!("{e:#}");
            if message.contains("401") || message.contains("403") {
                return Err(e);
            }
            if missing.len() > 1 {
                let half = missing.len() / 2;
                bulk_window(
                    intake,
                    client,
                    portal,
                    limiter,
                    &missing[..half],
                    range,
                    api,
                )?;
                return bulk_window(
                    intake,
                    client,
                    portal,
                    limiter,
                    &missing[half..],
                    range,
                    api,
                );
            }
            if message.contains("size limit") && range.start < range.end {
                let half = (range.end - range.start).num_days() / 2;
                let middle = range.start + chrono::Duration::days(half);
                bulk_window(
                    intake,
                    client,
                    portal,
                    limiter,
                    &missing,
                    DateRange::new(range.start, middle)?,
                    api,
                )?;
                return bulk_window(
                    intake,
                    client,
                    portal,
                    limiter,
                    &missing,
                    DateRange::new(middle.succ_opt().unwrap(), range.end)?,
                    api,
                );
            }
            return intake.issue(Some(&missing[0].code), None, range, "failed", message);
        }
    };
    let mut seen = HashSet::new();
    for record in records {
        let id = digit_string(record.get("id"), "internal station ID")?;
        let station = missing
            .iter()
            .find(|s| s.id == id)
            .context("ANA returned an unrequested catalog ID")?;
        ensure!(seen.insert(id), "ANA returned a duplicate station result");
        ensure!(
            public_station_codes_match(
                &digit_string(record.get("codigoEstacao"), "public station code")?,
                &station.code
            ),
            "ANA bulk station identity mismatch"
        );
        let bytes = serde_json::to_vec(&vec![record])?;
        let path = intake
            .downloads
            .join("ana-hidroweb")
            .join(&station.id)
            .join(format!("{}--{}.json", range.start, range.end));
        retain_json(&path, &bytes)?;
        emit_retained(intake, station, range, &bytes)?;
    }
    for station in &missing {
        if !seen.contains(&station.id) {
            if missing.len() > 1 {
                bulk_window(
                    intake,
                    client,
                    portal,
                    limiter,
                    std::slice::from_ref(station),
                    range,
                    api,
                )?;
            } else {
                intake.issue(
                    Some(&station.code),
                    None,
                    range,
                    "failed",
                    "ANA omitted the requested station from its response",
                )?;
            }
        }
    }
    Ok(())
}
fn emit_retained(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    station: &CatalogStation,
    range: DateRange,
    bytes: &[u8],
) -> Result<()> {
    let request = intake.request;
    intake.unit(Some(&station.code), range, |emit| {
        for mut b in parse(
            bytes,
            &station.code,
            &station.id,
            range,
            request.source_timezone.as_ref(),
        )? {
            station.describe(&mut b);
            emit(b)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod bulk_tests {
    use super::*;
    use crate::{
        acquisition::{
            AcquisitionOptions, Report, Request, Source,
            bulk::Intake,
            common::http::test_support::{response, server_with_timeout},
        },
        store::{Collection, Selection},
    };
    fn directory() -> tempfile::TempDir {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("runs/lib-improvements/ana-tests");
        std::fs::create_dir_all(&p).unwrap();
        tempfile::tempdir_in(p).unwrap()
    }
    fn record(id: u64, code: &str) -> Value {
        serde_json::json!({"id":id,"codigoEstacao":code,"medicoes":[{"id":{"horEstacao":id,"horDataHora":"2024-01-01T00:00:00.003+0000"},"horChuva":0.,"horQChuva":0,"horNivelAdotado":1.,"horQNivelAdotado":0,"horVazao":null,"horQVazao":0}]})
    }
    fn catalog(id: u64, code: &str) -> CatalogStation {
        parse_catalog_station(
            &serde_json::json!({"id":id,"codigoEstacao":code,"nomeEstado":"RIO GRANDE DO SUL"}),
        )
        .unwrap()
    }
    #[test]
    fn multi_station_export_uses_one_request_and_retained_inputs_are_opt_in() -> Result<()> {
        let dir = directory();
        let stations = vec![catalog(101, "001"), catalog(102, "002")];
        let body = serde_json::to_vec(&vec![record(101, "001"), record(102, "002")])?;
        let (url, worker) = server_with_timeout(
            vec![response("200 OK", &[], &body)],
            std::time::Duration::from_secs(120),
        );
        let mut r = Request::new(
            Source::AnaTelemetry,
            DateRange::new("2024-01-01".parse()?, "2024-01-01".parse()?)?,
        );
        r.variables = vec!["water_level".into()];
        let mut c = Collection::create(dir.path().join("out"))?;
        let mut opts = AcquisitionOptions::default();
        opts.filter.states = vec!["RS".into()];
        let portal = PortalConfig {
            signing_key: b"non-secret-fixture".to_vec(),
            issuer: "fixture".into(),
            permissions: vec!["read".into()],
        };
        let mut limiter = RequestRateLimiter::default();
        let mut intake = Intake {
            request: &r,
            options: &opts,
            collection: &mut c,
            downloads: dir.path(),
            report: Report::default(),
        };
        bulk_window(
            &mut intake,
            &hidroweb::portal_client()?,
            &portal,
            &mut limiter,
            &stations,
            r.range,
            &format!("{url}/"),
        )?;
        assert_eq!(intake.report.samples, 2);
        let requests = worker.join().unwrap();
        assert_eq!(requests.len(), 1);
        let target = requests[0][0].split_whitespace().nth(1).unwrap();
        let parsed = reqwest::Url::parse(&format!("{url}{target}"))?;
        let params = parsed.query_pairs().collect::<BTreeMap<_, _>>();
        assert_eq!(params["codigosEstacoes"], "101,102");
        assert_eq!(
            c.read("ana/telemetry-json/001/water_level", &Selection::default())?
                .times,
            ["2024-01-01T00:00:00.003+0000"]
        );
        opts.reuse_downloads = true;
        let mut intake = Intake {
            request: &r,
            options: &opts,
            collection: &mut c,
            downloads: dir.path(),
            report: Report::default(),
        };
        // The server is closed: success proves no new measurement request.
        bulk_window(
            &mut intake,
            &hidroweb::portal_client()?,
            &portal,
            &mut limiter,
            &stations,
            r.range,
            &format!("{url}/"),
        )?;
        assert_eq!(intake.report.samples, 2);
        Ok(())
    }
    #[test]
    fn omitted_bulk_station_is_retried_individually() -> Result<()> {
        let dir = directory();
        let stations = vec![catalog(101, "1"), catalog(102, "2")];
        let first = serde_json::to_vec(&vec![record(101, "1")])?;
        let second = serde_json::to_vec(&vec![record(102, "2")])?;
        let (url, worker) = server_with_timeout(
            vec![
                response("200 OK", &[], &first),
                response("200 OK", &[], &second),
            ],
            std::time::Duration::from_secs(120),
        );
        let r = Request::new(
            Source::AnaTelemetry,
            DateRange::new("2024-01-01".parse()?, "2024-01-01".parse()?)?,
        );
        let mut c = Collection::create(dir.path().join("out"))?;
        let options = AcquisitionOptions::default();
        let portal = PortalConfig {
            signing_key: b"non-secret-fixture".to_vec(),
            issuer: "fixture".into(),
            permissions: vec!["read".into()],
        };
        let mut intake = Intake {
            request: &r,
            options: &options,
            collection: &mut c,
            downloads: dir.path(),
            report: Report::default(),
        };
        bulk_window(
            &mut intake,
            &hidroweb::portal_client()?,
            &portal,
            &mut RequestRateLimiter::default(),
            &stations,
            r.range,
            &format!("{url}/"),
        )?;
        assert!(intake.report.issues.is_empty());
        assert_eq!(worker.join().unwrap().len(), 2);
        assert_eq!(c.list()?.len(), 6);
        Ok(())
    }
}

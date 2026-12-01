//! Public HidroWeb telemetry catalog and native JSON measurements.
use crate::{
    Batch, DateRange, SeriesBuilder,
    ana_hidroweb::{PortalConfig, RequestRateLimiter, fetch_public_authenticated_json},
};
use anyhow::{Context, Result, ensure};
use reqwest::{Url, blocking::Client};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
const CATALOG_PAGE_SIZE: usize = 100;
const MAX_CATALOG_PAGES: usize = 1000;
const MAX_CATALOG_STATIONS: usize = 100_000;
#[derive(Clone, Debug)]
struct Station {
    code: String,
    name: Option<String>,
    municipality: Option<String>,
    uf: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    elevation_m: Option<f64>,
}
#[derive(Clone, Debug)]
pub(crate) struct CatalogStation {
    pub(crate) id: String,
    pub(crate) code: String,
    station: Station,
}
impl CatalogStation {
    pub(crate) fn describe(&self, batch: &mut Batch) {
        let s = &self.station;
        for (name, value) in [
            ("name", s.name.clone()),
            ("municipality", s.municipality.clone()),
            ("uf", s.uf.clone()),
            ("latitude", s.latitude.map(|v| v.to_string())),
            ("longitude", s.longitude.map(|v| v.to_string())),
            ("elevation_m", s.elevation_m.map(|v| v.to_string())),
        ] {
            if let Some(value) = value {
                batch.dataset.attributes.insert(name.into(), value);
            }
        }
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
        station: Station {
            code,
            name: text_field(object, "nome"),
            municipality: text_field(object, "nomeMunicipio"),
            uf: text_field(object, "nomeEstado"),
            latitude,
            longitude,
            elevation_m,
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
        chua_store::time_key(time)?;
        let date = chrono::NaiveDate::parse_from_str(
            time.get(..10).context("short ANA time")?,
            "%Y-%m-%d",
        )?;
        if !range.contains(date) {
            continue;
        }
        for (field, quality, variable, units) in [
            ("horChuva", "horQChuva", "rain", "mm"),
            ("horNivelAdotado", "horQNivelAdotado", "level", "cm"),
            ("horVazao", "horQVazao", "flow", "m3/s"),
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
                    "as_published",
                )
            });
            builder.push(time, value)?;
        }
    }
    groups.into_values().map(SeriesBuilder::finish).collect()
}

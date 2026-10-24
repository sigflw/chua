use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, Utc};
use reqwest::{Url, blocking::Client};
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    adapters::FetchResult,
    ana_hidroweb::{self, PortalConfig, RequestRateLimiter, fetch_public_authenticated_json},
    db::{self, CheckedCoverage, Coverage, ImportCounts, StagedObservation, Station, Variable},
};

const PROVIDER: &str = "ana";
const STATION_TYPE: &str = "telemetry";
const PRODUCT: &str = "hidroweb-telemetry-json";
const API: &str = "https://www.snirh.gov.br/hidroweb/rest/api/";
const CATALOG_PAGE_SIZE: usize = 100;
const MAX_CATALOG_STATIONS: usize = 100_000;
const MAX_CATALOG_PAGES: usize = 1_000;
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_REQUEST_WINDOW_DAYS: u64 = 3650;
pub const MIN_REQUEST_WINDOW_DAYS: u64 = 3;
pub const MAX_REQUEST_WINDOW_DAYS: u64 = i64::MAX as u64;
const MAX_COVERAGE_EXAMPLES: usize = 5;

const VARIABLES: [Variable; 3] = [
    Variable {
        code: "ana_telemetry_rainfall",
        unit: "mm",
        interval: "as_published",
        statistic: "as_published",
        description: "ANA telemetry rainfall as published",
    },
    Variable {
        code: "ana_telemetry_level",
        unit: "cm",
        interval: "as_published",
        statistic: "as_published",
        description: "ANA telemetry water level as published",
    },
    Variable {
        code: "ana_telemetry_discharge",
        unit: "m3/s",
        interval: "as_published",
        statistic: "as_published",
        description: "ANA telemetry discharge as published",
    },
];

const MEASUREMENTS: [(&str, &str, &str); 3] = [
    ("horChuva", "horQChuva", "ana_telemetry_rainfall"),
    ("horNivelAdotado", "horQNivelAdotado", "ana_telemetry_level"),
    ("horVazao", "horQVazao", "ana_telemetry_discharge"),
];

#[derive(Clone, Copy)]
enum StartSpec {
    Latest,
    Date(NaiveDate),
}

#[derive(Clone, Debug)]
struct CatalogStation {
    id: String,
    code: String,
    station: Station,
    station_type_label: Option<String>,
    first_observed: Option<String>,
    last_observed: Option<String>,
}

struct CatalogPage<'a> {
    content: &'a [Value],
    total: u64,
    total_pages: u64,
    last: bool,
}

#[derive(Default)]
struct Range {
    first: Option<String>,
    last: Option<String>,
    rows: u64,
}

#[derive(Debug)]
struct ParsedWindow {
    rows: Vec<StagedObservation>,
    coverage: Vec<Coverage>,
    checked: Vec<CheckedCoverage>,
    counts: ImportCounts,
    variables: BTreeSet<String>,
    available_through: BTreeMap<String, NaiveDate>,
    actual_start: Option<String>,
    actual_end: Option<String>,
}

#[derive(Default)]
struct SeriesCoverageWarning {
    no_observations: usize,
    no_observation_examples: Vec<String>,
    stale: usize,
    stale_examples: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn run_fetch(
    connection: &mut Connection,
    request_id: &str,
    stations_arg: &str,
    mode: &str,
    start_arg: &str,
    end_arg: &str,
    variables_arg: &str,
    request_window_days: u64,
) -> Result<FetchResult> {
    ensure!(
        mode.eq_ignore_ascii_case("historical") || mode.eq_ignore_ascii_case("incremental"),
        "--mode must be historical or incremental"
    );
    ensure!(
        request_window_days >= MIN_REQUEST_WINDOW_DAYS,
        "--request-window-days must be at least {MIN_REQUEST_WINDOW_DAYS} to include the one-day padding on each end"
    );
    ensure!(
        request_window_days <= MAX_REQUEST_WINDOW_DAYS,
        "--request-window-days must not exceed {MAX_REQUEST_WINDOW_DAYS}"
    );
    let requested_stations = parse_stations(stations_arg)?;
    let all_stations = requested_stations.is_none();
    let start_spec = parse_start(start_arg)?;
    let today = Utc::now().date_naive();
    let end = if end_arg.eq_ignore_ascii_case("now") {
        today
    } else {
        parse_date(end_arg, "--end")?
    };
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current UTC date {today}"
    );
    let end_exclusive = end
        .checked_add_days(Days::new(1))
        .context("--end date cannot be advanced to the next UTC midnight")?;
    if let StartSpec::Date(start) = start_spec {
        ensure!(start <= end, "resolved start {start} is after end {end}");
    }
    let selected_variables = parse_variables(variables_arg)?;

    db::register_provider(
        connection,
        PROVIDER,
        "Agência Nacional de Águas e Saneamento Básico",
        "https://www.gov.br/ana/",
    )?;
    for (index, variable) in VARIABLES.iter().enumerate() {
        db::seed_variable(
            connection,
            variable.code,
            variable.unit,
            variable.interval,
            variable.statistic,
            variable.description,
            &serde_json::json!({
                "product": PRODUCT,
                "source_field": match index {
                    0 => "horChuva",
                    1 => "horNivelAdotado",
                    _ => "horVazao",
                }
            })
            .to_string(),
        )?;
    }

    let client = ana_hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(connection, &client, request_id, &mut limiter)?;
    let catalog = match requested_stations.as_deref() {
        Some(codes) => {
            let mut stations = Vec::new();
            for code in codes {
                stations.extend(catalog_stations(
                    connection,
                    &client,
                    &portal,
                    request_id,
                    &mut limiter,
                    API,
                    Some(code),
                )?);
            }
            stations
        }
        None => catalog_stations(
            connection,
            &client,
            &portal,
            request_id,
            &mut limiter,
            API,
            None,
        )?,
    };
    let (stations, mut failures) = select_stations(catalog, requested_stations)?;
    ensure!(
        !stations.is_empty(),
        "ANA telemetry station selection is empty"
    );

    let mut counts = ImportCounts::default();
    let mut variables = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut coverage_warnings = BTreeMap::new();
    let mut artifacts = Vec::new();
    let mut resolved_starts = BTreeMap::new();
    let mut successful_stations = 0;

    for catalog_station in &stations {
        let station_id = store_station(connection, catalog_station)?;
        let starts = match resolve_starts(
            connection,
            station_id,
            catalog_station,
            start_spec,
            end,
            &selected_variables,
        ) {
            Ok(starts) => starts,
            Err(error) if all_stations => {
                failures.push(format!("{}: {error:#}", catalog_station.code));
                continue;
            }
            Err(error) => return Err(error),
        };
        for (index, start) in &starts {
            let code = VARIABLES[*index].code;
            resolved_starts.insert(
                format!("{}/{}", catalog_station.code, code),
                start.format("%Y-%m-%d").to_string(),
            );
            if mode.eq_ignore_ascii_case("incremental")
                && end.signed_duration_since(*start).num_days() > 60
            {
                warnings.push(format!(
                    "ANA telemetry {}/{} incremental request spans more than 60 days ({} through {end}); retrieval may be large",
                    catalog_station.code,
                    code,
                    start
                ));
            }
        }
        db::update_resolution(
            connection,
            request_id,
            &serde_json::to_string(&resolved_starts)?,
            &end.format("%Y-%m-%d").to_string(),
            &serde_json::to_string(&warnings)?,
        )?;
        let mut station_completed = false;
        let mut station_available_through = BTreeMap::new();
        let station_result = run_station_windows(
            connection,
            &client,
            &portal,
            request_id,
            &mut limiter,
            API,
            catalog_station,
            station_id,
            &starts,
            &selected_variables,
            request_window_days,
            end_exclusive,
            &mut counts,
            &mut variables,
            &mut station_available_through,
            &mut station_completed,
        );
        match station_result {
            Ok(()) => {
                successful_stations += 1;
                artifacts.push(catalog_station.code.clone());
                record_station_coverage(
                    &mut coverage_warnings,
                    &catalog_station.code,
                    &station_available_through,
                    &selected_variables,
                    end,
                );
            }
            Err(error) if all_stations => {
                if station_completed {
                    successful_stations += 1;
                    artifacts.push(catalog_station.code.clone());
                }
                failures.push(format!("{}: {error:#}", catalog_station.code));
            }
            Err(error) => return Err(error),
        }
    }

    warnings.extend(format_coverage_warnings(&coverage_warnings, end));
    warnings.sort();
    warnings.dedup();
    failures.sort();
    Ok(FetchResult {
        end: end.format("%Y-%m-%d").to_string(),
        years: Vec::new(),
        artifacts,
        stations: successful_stations,
        variables: variables.into_iter().collect(),
        counts,
        warnings,
        failures,
    })
}

fn catalog_stations(
    connection: &Connection,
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
            connection,
            client,
            portal,
            request_id,
            None,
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
            if let Some(code) = public_code {
                ensure!(
                    station.code == code,
                    "ANA telemetry station lookup for public code {code} returned public code {}",
                    station.code
                );
            }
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
            region: None,
            uf: text_field(object, "nomeEstado"),
            latitude,
            longitude,
            elevation_m,
            founded_on: None,
        },
        station_type_label: text_field(object, "tipoEstacao"),
        first_observed: text_field(object, "menorDataPeriodo"),
        last_observed: text_field(object, "maiorDataPeriodo"),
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

fn select_stations(
    catalog: Vec<CatalogStation>,
    requested: Option<Vec<String>>,
) -> Result<(Vec<CatalogStation>, Vec<String>)> {
    let mut by_code: HashMap<String, Vec<CatalogStation>> = HashMap::new();
    for station in catalog {
        by_code
            .entry(station.code.clone())
            .or_default()
            .push(station);
    }
    match requested {
        Some(codes) => {
            let mut selected = Vec::with_capacity(codes.len());
            for code in codes {
                match by_code.get(&code).map(Vec::as_slice) {
                    Some([station]) => selected.push(station.clone()),
                    Some(_) => bail!(
                        "ANA telemetry public station code {code} maps to multiple internal IDs"
                    ),
                    None => bail!(
                        "ANA telemetry public station code {code} was not found in the catalog"
                    ),
                }
            }
            Ok((selected, Vec::new()))
        }
        None => {
            let mut selected = Vec::new();
            let mut failures = Vec::new();
            for (code, matches) in by_code {
                if matches.len() == 1 {
                    selected.push(matches.into_iter().next().expect("one matching station"));
                } else {
                    failures.push(format!(
                        "{code}: public station code maps to multiple internal IDs"
                    ));
                }
            }
            selected.sort_by(|left, right| left.code.cmp(&right.code));
            failures.sort();
            Ok((selected, failures))
        }
    }
}

fn store_station(connection: &Connection, station: &CatalogStation) -> Result<i64> {
    let station_id = db::store_station_for(
        connection,
        PROVIDER,
        STATION_TYPE,
        PRODUCT,
        &station.station,
    )?;
    let metadata = serde_json::json!({
        "source_product": PRODUCT,
        "ana_internal_station_id": station.id,
        "ana_public_station_code": station.code,
        "station_type": station.station_type_label,
        "first_observed": station.first_observed,
        "last_observed": station.last_observed,
    });
    connection.execute(
        "UPDATE station SET provider_metadata_json=?2 WHERE station_id=?1",
        rusqlite::params![station_id, metadata.to_string()],
    )?;
    Ok(station_id)
}

fn resolve_starts(
    connection: &Connection,
    station_id: i64,
    station: &CatalogStation,
    start_spec: StartSpec,
    end: NaiveDate,
    selected_variables: &[usize],
) -> Result<BTreeMap<usize, NaiveDate>> {
    let mut starts = BTreeMap::new();
    for index in selected_variables {
        let variable = VARIABLES[*index];
        let start = match start_spec {
            StartSpec::Date(date) => date,
            StartSpec::Latest => {
                let latest = db::latest_for_series_identity(
                    connection,
                    PROVIDER,
                    STATION_TYPE,
                    &station.code,
                    PRODUCT,
                    variable.code,
                    variable.interval,
                    variable.statistic,
                    "as_published",
                    "UTC",
                )?
                .with_context(|| {
                    format!(
                        "--start latest has no successful ANA telemetry synchronization state for {}/{}",
                        station.code, variable.code
                    )
                })?;
                checkpoint_date(&latest)?
            }
        };
        ensure!(
            start <= end,
            "resolved ANA telemetry latest boundary {start} is after requested end {end} for {}/{}",
            station.code,
            variable.code
        );
        db::ensure_series_for(
            connection,
            station_id,
            PRODUCT,
            variable.code,
            variable.interval,
            variable.statistic,
            "as_published",
            "UTC",
        )?;
        starts.insert(*index, start);
    }
    Ok(starts)
}

#[allow(clippy::too_many_arguments)]
fn run_station_windows(
    connection: &mut Connection,
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    api: &str,
    station: &CatalogStation,
    station_id: i64,
    starts: &BTreeMap<usize, NaiveDate>,
    selected_variables: &[usize],
    request_window_days: u64,
    end_exclusive: NaiveDate,
    total_counts: &mut ImportCounts,
    used_variables: &mut BTreeSet<String>,
    available_through: &mut BTreeMap<String, NaiveDate>,
    completed_any: &mut bool,
) -> Result<()> {
    let start = *starts
        .values()
        .min()
        .context("ANA telemetry selection contains no variables")?;
    let mut window_start = start;
    while window_start < end_exclusive {
        let window_end = window_end(window_start, end_exclusive, request_window_days);
        let (remote_start, remote_end) =
            request_window_bounds(window_start, window_end, request_window_days)?;
        let requested_start = utc_midnight(remote_start);
        let requested_end = utc_midnight(remote_end);
        let artifact_key = format!("{}/{}..{}", station.code, window_start, window_end);
        let manifest_id = db::create_provider_manifest(
            connection,
            request_id,
            PROVIDER,
            PRODUCT,
            &artifact_key,
            &requested_start,
            &requested_end,
            "",
        )?;
        let url = request_url(api, &station.id, &requested_start, &requested_end)?;
        let body = match fetch_public_authenticated_json(
            connection,
            client,
            portal,
            request_id,
            Some(manifest_id),
            limiter,
            url.as_str(),
            MAX_RESPONSE_BYTES,
            "retrieving ANA telemetry measurements",
        ) {
            Ok(body) => body,
            Err(error) => {
                db::update_manifest_failure(connection, manifest_id, &format!("{error:#}"))?;
                return Err(error);
            }
        };
        db::update_manifest_response(
            connection,
            manifest_id,
            None,
            None,
            Some(body.len() as u64),
            "downloaded",
        )?;
        let response: Value = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(error) => {
                db::update_manifest_parse_failure(
                    connection,
                    manifest_id,
                    &ImportCounts::default(),
                    &format!("ANA telemetry response is invalid JSON: {error}"),
                )?;
                return Err(error).context("ANA telemetry response is invalid JSON");
            }
        };
        db::mark_manifest_importing(connection, manifest_id)?;
        db::clear_staging(connection)?;
        let parsed = match parse_measurements(
            connection,
            &response,
            station,
            station_id,
            request_id,
            starts,
            selected_variables,
            window_start,
            window_end,
        ) {
            Ok(mut parsed) => {
                parsed.counts.fetched_bytes = body.len() as u64;
                parsed
            }
            Err(error) => {
                db::clear_staging(connection)?;
                db::update_manifest_parse_failure(
                    connection,
                    manifest_id,
                    &ImportCounts::default(),
                    &format!("{error:#}"),
                )?;
                return Err(error).context("validating ANA telemetry measurements");
            }
        };
        if let Err(error) = db::stage_batch(connection, &parsed.rows) {
            db::clear_staging(connection)?;
            db::update_manifest_parse_failure(
                connection,
                manifest_id,
                &parsed.counts,
                &format!("{error:#}"),
            )?;
            return Err(error).context("staging ANA telemetry measurements");
        }
        let applied = match db::apply_staged_import(
            connection,
            request_id,
            manifest_id,
            &parsed.counts,
            &parsed.coverage,
            &parsed.checked,
            parsed.actual_start.as_deref(),
            parsed.actual_end.as_deref(),
        ) {
            Ok(applied) => applied,
            Err(error) => {
                db::clear_staging(connection)?;
                db::update_manifest_parse_failure(
                    connection,
                    manifest_id,
                    &parsed.counts,
                    &format!("{error:#}"),
                )?;
                return Err(error)
                    .context("committing ANA telemetry observations and synchronization state");
            }
        };
        add_counts(total_counts, &applied);
        used_variables.extend(parsed.variables.iter().cloned());
        for (variable, date) in &parsed.available_through {
            available_through
                .entry(variable.clone())
                .and_modify(|current| *current = (*current).max(*date))
                .or_insert(*date);
        }
        *completed_any = true;
        window_start = window_end;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_measurements(
    connection: &Connection,
    response: &Value,
    station: &CatalogStation,
    station_id: i64,
    request_id: &str,
    starts: &BTreeMap<usize, NaiveDate>,
    selected_variables: &[usize],
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<ParsedWindow> {
    let records = response
        .as_array()
        .context("ANA telemetry response is not a station array")?;
    let record = match records.as_slice() {
        [record] => record,
        [] => bail!(
            "ANA telemetry response contains no record for station {}",
            station.code
        ),
        _ => bail!(
            "ANA telemetry response returned more than one station for {}",
            station.code
        ),
    };
    let object = record
        .as_object()
        .context("ANA telemetry station result is not an object")?;
    ensure!(
        digit_string(object.get("id"), "measurement station ID")? == station.id,
        "ANA telemetry response internal station ID does not match catalog for {}",
        station.code
    );
    ensure!(
        digit_string(
            object.get("codigoEstacao"),
            "measurement public station code"
        )? == station.code,
        "ANA telemetry response public station code does not match catalog"
    );
    let measurements = object
        .get("medicoes")
        .and_then(Value::as_array)
        .context("ANA telemetry station result has no measurements array")?;
    let mut seen_times = HashSet::new();
    let mut ranges: HashMap<usize, Range> = HashMap::new();
    let mut rows = Vec::new();
    let mut variables = BTreeSet::new();
    let mut available_through = BTreeMap::new();
    let mut actual_start: Option<String> = None;
    let mut actual_end: Option<String> = None;
    let mut counts = ImportCounts::default();
    for measurement in measurements {
        let measurement = measurement
            .as_object()
            .context("ANA telemetry measurement is not an object")?;
        let allowed: HashSet<&str> = [
            "id",
            "horQChuva",
            "horChuva",
            "horQNivelAdotado",
            "horNivelAdotado",
            "horQVazao",
            "horVazao",
        ]
        .into_iter()
        .collect();
        if let Some(field) = measurement
            .keys()
            .find(|key| !allowed.contains(key.as_str()))
        {
            bail!("ANA telemetry measurement contains unknown field {field:?}");
        }
        let identity = measurement
            .get("id")
            .and_then(Value::as_object)
            .context("ANA telemetry measurement ID is not an object")?;
        if let Some(field) = identity
            .keys()
            .find(|key| key.as_str() != "horEstacao" && key.as_str() != "horDataHora")
        {
            bail!("ANA telemetry measurement ID contains unknown field {field:?}");
        }
        ensure!(
            digit_string(identity.get("horEstacao"), "measurement station ID")? == station.id,
            "ANA telemetry measurement ID does not match catalog for {}",
            station.code
        );
        let source_time = identity
            .get("horDataHora")
            .and_then(Value::as_str)
            .context("ANA telemetry measurement has no source timestamp")?;
        let timestamp = parse_source_time(source_time)?;
        let utc_timestamp = timestamp.with_timezone(&Utc);
        let utc_date = utc_timestamp.date_naive();
        let observed_at = utc_timestamp.to_rfc3339_opts(SecondsFormat::Millis, true);
        if utc_date < window_start || utc_date >= window_end {
            continue;
        }
        ensure!(
            seen_times.insert(observed_at.clone()),
            "ANA telemetry response contains a duplicate timestamp"
        );
        if actual_start
            .as_ref()
            .is_none_or(|current| observed_at < *current)
        {
            actual_start = Some(observed_at.clone());
        }
        if actual_end
            .as_ref()
            .is_none_or(|current| observed_at > *current)
        {
            actual_end = Some(observed_at.clone());
        }
        for index in selected_variables {
            let start = starts[index];
            if utc_date < start {
                continue;
            }
            let (value_field, quality_field, _) = MEASUREMENTS[*index];
            let source_value = measurement
                .get(value_field)
                .with_context(|| format!("ANA telemetry measurement has no {value_field} value"))?;
            let quality = measurement.get(quality_field).with_context(|| {
                format!("ANA telemetry measurement has no {quality_field} quality field")
            })?;
            let value = if source_value.is_null() {
                None
            } else {
                let number = source_value.as_f64().with_context(|| {
                    format!("ANA telemetry {value_field} is not numeric or null")
                })?;
                ensure!(
                    number.is_finite(),
                    "ANA telemetry {value_field} is not finite"
                );
                Some(number)
            };
            let variable = VARIABLES[*index];
            let series_id = db::ensure_series_for(
                connection,
                station_id,
                PRODUCT,
                variable.code,
                variable.interval,
                variable.statistic,
                "as_published",
                "UTC",
            )?;
            rows.push(StagedObservation {
                series_id,
                observed_at: observed_at.clone(),
                source_record_key: String::new(),
                source_time: source_time.to_owned(),
                time_basis: "UTC".to_owned(),
                value,
                source_value: source_value.to_string(),
                source_unit: variable.unit.to_owned(),
                quality_flags: serde_json::json!({
                    "source_quality_field": quality_field,
                    "source_quality": quality
                })
                .to_string(),
                request_id: request_id.to_owned(),
                imported_at: db::now_text(),
            });
            let range = ranges.entry(*index).or_default();
            if range
                .first
                .as_ref()
                .is_none_or(|current| observed_at < *current)
            {
                range.first = Some(observed_at.clone());
            }
            if range
                .last
                .as_ref()
                .is_none_or(|current| observed_at > *current)
            {
                range.last = Some(observed_at.clone());
            }
            range.rows += 1;
            variables.insert(variable.code.to_owned());
            counts.parsed_rows += 1;
        }
    }
    let mut coverage = Vec::new();
    let mut checked = Vec::new();
    for (index, range) in ranges {
        let (Some(first_at), Some(last_at)) = (range.first, range.last) else {
            continue;
        };
        let variable = VARIABLES[index];
        let series_id = db::ensure_series_for(
            connection,
            station_id,
            PRODUCT,
            variable.code,
            variable.interval,
            variable.statistic,
            "as_published",
            "UTC",
        )?;
        let last_date = parse_source_time(&last_at)?
            .with_timezone(&Utc)
            .date_naive();
        checked.push(CheckedCoverage {
            series_id,
            requested_start: utc_midnight(starts[&index]),
            checked_through: last_at.clone(),
        });
        coverage.push(Coverage {
            series_id,
            first_at,
            last_at,
            rows: range.rows,
        });
        available_through.insert(variable.code.to_owned(), last_date);
    }
    Ok(ParsedWindow {
        rows,
        coverage,
        checked,
        counts,
        variables,
        available_through,
        actual_start,
        actual_end,
    })
}

fn parse_source_time(value: &str) -> Result<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .with_context(|| format!("invalid ANA telemetry timestamp {value:?}"))
}

fn request_url(api: &str, internal_id: &str, start: &str, end: &str) -> Result<Url> {
    let mut url = Url::parse(api)?.join("documento/gerarTelemetricas")?;
    url.query_pairs_mut()
        .append_pair("codigosEstacoes", internal_id)
        .append_pair("tipoArquivo", "3")
        .append_pair("periodoInicial", start)
        .append_pair("periodoFinal", end);
    Ok(url)
}

fn request_window_bounds(
    start: NaiveDate,
    end: NaiveDate,
    max_remote_days: u64,
) -> Result<(NaiveDate, NaiveDate)> {
    ensure!(
        max_remote_days >= MIN_REQUEST_WINDOW_DAYS,
        "--request-window-days must be at least {MIN_REQUEST_WINDOW_DAYS}"
    );
    let remote_start = start
        .checked_sub_days(Days::new(1))
        .context("ANA telemetry window start cannot be padded by one calendar day")?;
    let remote_end = end
        .checked_add_days(Days::new(1))
        .context("ANA telemetry window end cannot be padded by one calendar day")?;
    let elapsed_days = remote_end.signed_duration_since(remote_start).num_days();
    ensure!(
        elapsed_days >= 0 && elapsed_days as u64 <= max_remote_days,
        "padded ANA telemetry request window exceeds {max_remote_days} elapsed days"
    );
    Ok((remote_start, remote_end))
}

fn utc_midnight(date: NaiveDate) -> String {
    NaiveDateTime::new(date, NaiveTime::MIN)
        .and_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn window_end(start: NaiveDate, end_exclusive: NaiveDate, max_remote_days: u64) -> NaiveDate {
    start
        .checked_add_days(Days::new(max_remote_days - 2))
        .map_or(end_exclusive, |date| date.min(end_exclusive))
}

fn parse_stations(value: &str) -> Result<Option<Vec<String>>> {
    if value.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let mut seen = HashSet::new();
    let stations = value
        .split(',')
        .map(str::trim)
        .map(|station| {
            ensure!(
                !station.is_empty()
                    && station.len() <= 20
                    && station.bytes().all(|byte| byte.is_ascii_digit()),
                "ANA telemetry station codes must be comma-separated numeric public codes"
            );
            ensure!(
                seen.insert(station.to_owned()),
                "ANA telemetry station selection contains duplicate code {station}"
            );
            Ok(station.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !stations.is_empty(),
        "ANA telemetry station selection is empty"
    );
    Ok(Some(stations))
}

fn parse_start(value: &str) -> Result<StartSpec> {
    if value.eq_ignore_ascii_case("latest") {
        return Ok(StartSpec::Latest);
    }
    Ok(StartSpec::Date(parse_date(value, "--start")?))
}

fn parse_date(value: &str, argument: &str) -> Result<NaiveDate> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .with_context(|| format!("invalid {argument} date {value:?}; use YYYY-MM-DD"))?;
    ensure!(
        date.format("%Y-%m-%d").to_string() == value,
        "invalid {argument} date {value:?}; use YYYY-MM-DD"
    );
    Ok(date)
}

fn parse_variables(value: &str) -> Result<Vec<usize>> {
    if value.trim().eq_ignore_ascii_case("all") {
        return Ok((0..VARIABLES.len()).collect());
    }
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in value.split(',').map(str::trim) {
        ensure!(
            !name.is_empty(),
            "ANA telemetry variable selection contains an empty name"
        );
        ensure!(
            seen.insert(name.to_owned()),
            "ANA telemetry variable selection contains duplicate {name}"
        );
        let index = VARIABLES
            .iter()
            .position(|variable| variable.code == name)
            .with_context(|| format!("unknown ANA telemetry variable {name:?}; use --variables all or a documented code"))?;
        selected.push(index);
    }
    ensure!(
        !selected.is_empty(),
        "ANA telemetry variable selection is empty"
    );
    Ok(selected)
}

fn checkpoint_date(value: &str) -> Result<NaiveDate> {
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(value) {
        return Ok(timestamp.with_timezone(&Utc).date_naive());
    }
    let date = value
        .get(..10)
        .context("ANA telemetry synchronization boundary is not a date or timestamp")?;
    parse_date(date, "ANA telemetry synchronization boundary")
}

fn add_counts(total: &mut ImportCounts, current: &ImportCounts) {
    total.parsed_rows += current.parsed_rows;
    total.inserted += current.inserted;
    total.updated += current.updated;
    total.missing += current.missing;
    total.rejected += current.rejected;
    total.fetched_bytes += current.fetched_bytes;
}

fn record_station_coverage(
    warnings: &mut BTreeMap<String, SeriesCoverageWarning>,
    station: &str,
    available_through: &BTreeMap<String, NaiveDate>,
    selected_variables: &[usize],
    requested_end: NaiveDate,
) {
    for index in selected_variables {
        let variable = VARIABLES[*index].code;
        let warning = warnings.entry(variable.to_owned()).or_default();
        match available_through.get(variable) {
            None => {
                warning.no_observations += 1;
                add_warning_example(&mut warning.no_observation_examples, station.to_owned());
            }
            Some(last_date) if *last_date < requested_end => {
                warning.stale += 1;
                add_warning_example(
                    &mut warning.stale_examples,
                    format!("{station} through {last_date}"),
                );
            }
            Some(_) => {}
        }
    }
}

fn add_warning_example(examples: &mut Vec<String>, example: String) {
    if examples.len() < MAX_COVERAGE_EXAMPLES {
        examples.push(example);
    }
}

fn format_coverage_warnings(
    coverage: &BTreeMap<String, SeriesCoverageWarning>,
    requested_end: NaiveDate,
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (variable, coverage) in coverage {
        if coverage.no_observations > 0 {
            warnings.push(format!(
                "requested ANA telemetry variable {variable} had no observations for {} station(s) in the requested range (examples: {})",
                coverage.no_observations,
                coverage.no_observation_examples.join(", ")
            ));
        }
        if coverage.stale > 0 {
            warnings.push(format!(
                "requested ANA telemetry variable {variable} had data ending before requested end {requested_end} for {} station(s) (examples: {})",
                coverage.stale,
                coverage.stale_examples.join(", ")
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        thread,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use super::*;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn fixture(path: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn fresh_path() -> PathBuf {
        let index = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "ana-telemetry-test-{}-{timestamp}-{index}.sqlite",
            std::process::id()
        ))
    }

    fn test_db() -> (Connection, PathBuf, String) {
        let path = fresh_path();
        let connection = db::open(&path).unwrap();
        db::register_provider(&connection, PROVIDER, "ANA", "https://www.gov.br/ana/").unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            PROVIDER,
            STATION_TYPE,
            "[\"65310001\"]",
            "[\"all\"]",
            "historical",
            "2026-10-20",
            "2026-10-20",
        )
        .unwrap();
        for variable in VARIABLES {
            db::seed_variable(
                &connection,
                variable.code,
                variable.unit,
                variable.interval,
                variable.statistic,
                variable.description,
                &serde_json::json!({"product": PRODUCT}).to_string(),
            )
            .unwrap();
        }
        db::clear_staging(&connection).unwrap();
        (connection, path, request_id)
    }

    fn remove_db(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    fn test_station() -> CatalogStation {
        let catalog = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-catalog-first-two.json"
        ));
        parse_catalog_station(&catalog["content"][0]).unwrap()
    }

    fn station_id(connection: &Connection, station: &CatalogStation) -> i64 {
        db::store_station_for(
            connection,
            PROVIDER,
            STATION_TYPE,
            PRODUCT,
            &station.station,
        )
        .unwrap()
    }

    fn all_starts(date: NaiveDate) -> BTreeMap<usize, NaiveDate> {
        (0..VARIABLES.len()).map(|index| (index, date)).collect()
    }

    fn mock_server(responses: Vec<(u16, Vec<u8>)>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let size = stream.read(&mut chunk).unwrap();
                    if size == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..size]);
                }
                requests.push(
                    String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .unwrap()
                        .to_owned(),
                );
                let reason = match status {
                    200 => "OK",
                    503 => "Service Unavailable",
                    _ => "Mock Status",
                };
                let retry_after = if status == 503 {
                    "Retry-After: 0\r\n"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n{retry_after}Connection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
            requests
        });
        (format!("http://{address}/rest/api/"), server)
    }

    fn apply_window(
        connection: &mut Connection,
        request_id: &str,
        parsed: &ParsedWindow,
    ) -> Result<ImportCounts> {
        let manifest_id = db::create_provider_manifest(
            connection,
            request_id,
            PROVIDER,
            PRODUCT,
            "65310001/2026-10-20..2026-10-21",
            "2026-10-20T00:00:00.000Z",
            "2026-10-21T00:00:00.000Z",
            "",
        )?;
        db::clear_staging(connection)?;
        db::stage_batch(connection, &parsed.rows)?;
        db::apply_staged_import(
            connection,
            request_id,
            manifest_id,
            &parsed.counts,
            &parsed.coverage,
            &parsed.checked,
            parsed.actual_start.as_deref(),
            parsed.actual_end.as_deref(),
        )
    }

    #[test]
    fn catalog_pagination_and_public_code_mapping_are_validated() {
        let mut page = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-catalog-first-two.json"
        ));
        page["size"] = Value::from(CATALOG_PAGE_SIZE as u64);
        page["totalPages"] = Value::from(66);
        let first = parse_catalog_page(&page, 0, CATALOG_PAGE_SIZE).unwrap();
        assert_eq!(first.content.len(), 2);
        assert_eq!(first.total, 6582);
        assert_eq!(first.total_pages, 66);
        assert!(!first.last);

        page["number"] = Value::from(65);
        page["last"] = Value::Bool(true);
        assert!(
            parse_catalog_page(&page, 65, CATALOG_PAGE_SIZE)
                .unwrap()
                .last
        );
        page["last"] = Value::Bool(false);
        assert!(parse_catalog_page(&page, 65, CATALOG_PAGE_SIZE).is_err());

        let catalog = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-catalog-first-two.json"
        ));
        let stations = catalog["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(parse_catalog_station)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let (selected, failures) =
            select_stations(stations.clone(), Some(vec!["65310001".to_owned()])).unwrap();
        assert!(failures.is_empty());
        assert_eq!(selected[0].code, "65310001");
        assert_eq!(selected[0].id, "261451040");
        assert!(select_stations(stations.clone(), Some(vec!["00000000".to_owned()])).is_err());

        let mut duplicate = stations[0].clone();
        duplicate.id = "999999999".to_owned();
        assert!(
            select_stations(
                vec![stations[0].clone(), duplicate],
                Some(vec!["65310001".to_owned()])
            )
            .is_err()
        );
    }

    #[test]
    fn explicit_catalog_lookup_filters_by_public_code_and_rejects_bad_mappings() {
        let (connection, path, request_id) = test_db();
        let mut matched_page = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-catalog-first-two.json"
        ));
        matched_page["content"] = Value::Array(vec![matched_page["content"][0].clone()]);
        matched_page["totalPages"] = Value::from(1);
        matched_page["totalElements"] = Value::from(1);
        matched_page["last"] = Value::Bool(true);
        matched_page["numberOfElements"] = Value::from(1);
        matched_page["size"] = Value::from(CATALOG_PAGE_SIZE as u64);
        matched_page["pageable"]["pageSize"] = Value::from(CATALOG_PAGE_SIZE as u64);

        let mut wrong_page = matched_page.clone();
        wrong_page["content"][0]["codigoEstacao"] = Value::String("65260001".to_owned());
        let mut empty_page = matched_page.clone();
        empty_page["content"] = Value::Array(Vec::new());
        empty_page["numberOfElements"] = Value::from(0);
        empty_page["totalPages"] = Value::from(0);
        empty_page["totalElements"] = Value::from(0);
        empty_page["last"] = Value::Bool(true);

        let (api, server) = mock_server(vec![
            (200, serde_json::to_vec(&matched_page).unwrap()),
            (200, serde_json::to_vec(&wrong_page).unwrap()),
            (200, serde_json::to_vec(&empty_page).unwrap()),
            (200, serde_json::to_vec(&matched_page).unwrap()),
        ]);
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let portal = PortalConfig {
            signing_key: b"test-only-mock-key".to_vec(),
            issuer: "test".to_owned(),
            permissions: vec!["public".to_owned()],
        };
        let mut limiter = RequestRateLimiter::default();

        let stations = catalog_stations(
            &connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
            Some("65310001"),
        )
        .unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].code, "65310001");
        assert_eq!(stations[0].id, "261451040");

        let error = catalog_stations(
            &connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
            Some("65310001"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("returned public code 65260001"));

        let missing = catalog_stations(
            &connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
            Some("00000000"),
        )
        .unwrap();
        assert!(select_stations(missing, Some(vec!["00000000".to_owned()])).is_err());

        let all = catalog_stations(
            &connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
            None,
        )
        .unwrap();
        assert_eq!(all.len(), 1);

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 4);
        for (request, expected_code) in
            requests
                .iter()
                .zip([Some("65310001"), Some("65310001"), Some("00000000"), None])
        {
            let target = request.split_whitespace().nth(1).unwrap();
            let url = Url::parse(&format!("http://localhost{target}")).unwrap();
            let query = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
            assert_eq!(query.get("id").map(String::as_str), expected_code);
            assert_eq!(query["page"], "0");
            assert_eq!(query["size"], CATALOG_PAGE_SIZE.to_string());
        }
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn station_coverage_warnings_are_scoped_and_report_stale_series() {
        let end = NaiveDate::from_ymd_opt(2026, 10, 21).unwrap();
        let selected = vec![0, 1, 2];
        let mut summary = BTreeMap::new();
        record_station_coverage(&mut summary, "station-a", &BTreeMap::new(), &selected, end);
        record_station_coverage(
            &mut summary,
            "station-b",
            &VARIABLES
                .iter()
                .map(|variable| (variable.code.to_owned(), end))
                .collect(),
            &selected,
            end,
        );
        record_station_coverage(
            &mut summary,
            "station-c",
            &BTreeMap::from([(
                VARIABLES[0].code.to_owned(),
                end.checked_sub_days(Days::new(1)).unwrap(),
            )]),
            &[0],
            end,
        );

        let warnings = format_coverage_warnings(&summary, end);
        let rainfall_without_coverage = warnings
            .iter()
            .find(|warning| {
                warning.contains(VARIABLES[0].code) && warning.contains("no observations")
            })
            .unwrap();
        assert!(rainfall_without_coverage.contains("station-a"));
        assert!(!rainfall_without_coverage.contains("station-b"));
        let stale_rainfall = warnings
            .iter()
            .find(|warning| {
                warning.contains(VARIABLES[0].code) && warning.contains("ending before")
            })
            .unwrap();
        assert!(stale_rainfall.contains("station-c through 2026-10-20"));
        assert!(stale_rainfall.contains("requested end 2026-10-21"));
        assert_eq!(warnings.len(), 4);
    }

    #[test]
    fn station_windows_pad_remote_dates_and_keep_success_before_a_failed_window() {
        let (mut connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let mut hourly = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        let template = hourly[0]["medicoes"][0].clone();
        let measurements = (0..24)
            .map(|hour| {
                let mut measurement = template.clone();
                measurement["id"]["horDataHora"] =
                    Value::String(format!("2026-10-20T{hour:02}:00:00.000+0000"));
                measurement
            })
            .collect::<Vec<_>>();
        hourly[0]["medicoes"] = Value::Array(measurements);
        let mut wrong_station = hourly.clone();
        wrong_station[0]["id"] = Value::from(261451041);
        let (api, server) = mock_server(vec![
            (503, Vec::new()),
            (200, serde_json::to_vec(&hourly).unwrap()),
            (200, serde_json::to_vec(&wrong_station).unwrap()),
        ]);
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let portal = PortalConfig {
            signing_key: b"test-only-mock-key".to_vec(),
            issuer: "test".to_owned(),
            permissions: vec!["public".to_owned()],
        };
        let mut limiter = RequestRateLimiter::default();
        let starts = all_starts(start);
        let end_exclusive = start.checked_add_days(Days::new(90 - 1)).unwrap();
        let mut counts = ImportCounts::default();
        let mut variables = BTreeSet::new();
        let mut available_through = BTreeMap::new();
        let mut completed = false;
        let result = run_station_windows(
            &mut connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
            &station,
            id,
            &starts,
            &[0, 1, 2],
            90,
            end_exclusive,
            &mut counts,
            &mut variables,
            &mut available_through,
            &mut completed,
        );
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("internal station ID does not match"));
        assert!(completed);
        assert_eq!(counts.inserted, 72);
        assert_eq!(counts.parsed_rows, 72);
        assert_eq!(variables.len(), 3);
        assert_eq!(available_through.len(), 3);
        assert!(available_through.values().all(|date| *date == start));

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 3);
        let urls = requests
            .iter()
            .map(|request| {
                let target = request.split_whitespace().nth(1).unwrap();
                Url::parse(&format!("http://localhost{target}")).unwrap()
            })
            .collect::<Vec<_>>();
        let first_query = urls[0]
            .query_pairs()
            .into_owned()
            .collect::<HashMap<_, _>>();
        assert_eq!(first_query["codigosEstacoes"], "261451040");
        assert_eq!(first_query["tipoArquivo"], "3");
        assert_eq!(first_query["periodoInicial"], "2026-10-19T00:00:00.000Z");
        assert_eq!(first_query["periodoFinal"], "2027-01-17T00:00:00.000Z");
        let second_query = urls[2]
            .query_pairs()
            .into_owned()
            .collect::<HashMap<_, _>>();
        assert_eq!(second_query["periodoInicial"], "2027-01-15T00:00:00.000Z");
        assert_eq!(second_query["periodoFinal"], "2027-01-18T00:00:00.000Z");

        type ManifestSummary = (i64, String, String, String, Option<String>, Option<String>);
        let manifests: Vec<ManifestSummary> = connection
            .prepare(
                "SELECT manifest_id,requested_start,requested_end,status,error,actual_end
                     FROM manifest WHERE request_id=?1 ORDER BY manifest_id",
            )
            .unwrap()
            .query_map([&request_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(manifests.len(), 2);
        let (first_manifest, first_id) = (&manifests[0], manifests[0].0);
        let (second_manifest, second_id) = (&manifests[1], manifests[1].0);
        assert_eq!(first_manifest.1, "2026-10-19T00:00:00.000Z");
        assert_eq!(first_manifest.2, "2027-01-17T00:00:00.000Z");
        assert_eq!(first_manifest.3, "completed");
        assert_eq!(
            first_manifest.5.as_deref(),
            Some("2026-10-20T23:00:00.000Z")
        );
        assert_eq!(second_manifest.1, "2027-01-15T00:00:00.000Z");
        assert_eq!(second_manifest.2, "2027-01-18T00:00:00.000Z");
        assert_eq!(second_manifest.3, "failed");
        assert!(
            second_manifest
                .4
                .as_deref()
                .unwrap()
                .contains("does not match")
        );

        let attempts: Vec<(i64, u32, i64, Option<String>)> = connection
            .prepare(
                "SELECT manifest_id,attempt_number,status_code,error FROM http_attempt
                 WHERE request_id=?1 ORDER BY attempt_id",
            )
            .unwrap()
            .query_map([&request_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(attempts.len(), 3);
        assert_eq!(
            attempts[0],
            (
                first_id,
                1,
                503,
                Some("transient HTTP status 503".to_owned())
            )
        );
        assert_eq!(attempts[1], (first_id, 2, 200, None));
        assert_eq!(attempts[2], (second_id, 1, 200, None));

        let rows: u64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 72);
        let failed_coverage: u64 = connection
            .query_row(
                "SELECT count(*) FROM publication_coverage WHERE manifest_id=?1",
                [second_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(failed_coverage, 0);
        for variable in VARIABLES {
            let latest = db::latest_for_series_identity(
                &connection,
                PROVIDER,
                STATION_TYPE,
                &station.code,
                PRODUCT,
                variable.code,
                variable.interval,
                variable.statistic,
                "as_published",
                "UTC",
            )
            .unwrap()
            .unwrap();
            assert_eq!(latest, "2026-10-20T23:00:00.000Z");
        }
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn variable_selection_and_public_window_url_keep_source_scope_explicit() {
        assert_eq!(parse_variables("all").unwrap(), vec![0, 1, 2]);
        assert_eq!(
            parse_variables("ana_telemetry_rainfall,ana_telemetry_discharge").unwrap(),
            vec![0, 2]
        );
        assert!(parse_variables("rain").is_err());
        assert!(parse_variables("ana_telemetry_rainfall,ana_telemetry_rainfall").is_err());

        let url = request_url(
            API,
            "261451040",
            "2026-10-20T00:00:00.000Z",
            "2026-10-21T00:00:00.000Z",
        )
        .unwrap();
        let query = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
        assert_eq!(query["codigosEstacoes"], "261451040");
        assert_eq!(query["tipoArquivo"], "3");
        assert_eq!(query["periodoInicial"], "2026-10-20T00:00:00.000Z");
        assert_eq!(query["periodoFinal"], "2026-10-21T00:00:00.000Z");
        assert!(!url.as_str().contains("Bearer"));
    }

    #[test]
    fn windows_are_contiguous_and_respect_the_configured_remote_day_limit() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 4, 2).unwrap();
        let first_end = window_end(start, end, 90);
        let second_end = window_end(first_end, end, 90);
        assert_eq!(first_end, NaiveDate::from_ymd_opt(2026, 3, 30).unwrap());
        assert_eq!(second_end, end);
        assert_eq!(first_end.signed_duration_since(start).num_days(), 88);
        assert_eq!(second_end.signed_duration_since(first_end).num_days(), 3);
        let (remote_start, remote_end) = request_window_bounds(start, first_end, 90).unwrap();
        assert_eq!(remote_start, NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        assert_eq!(remote_end, NaiveDate::from_ymd_opt(2026, 3, 31).unwrap());
        assert_eq!(
            remote_end.signed_duration_since(remote_start).num_days(),
            90
        );
        assert!(request_window_bounds(start, first_end, 89).is_err());
        assert!(request_window_bounds(start, first_end, 2).is_err());
        let exact_end = start.checked_add_days(Days::new(88)).unwrap();
        assert_eq!(window_end(start, exact_end, 90), exact_end);
        let minimum_end = start.checked_add_days(Days::new(2)).unwrap();
        let minimum_first_end = window_end(start, minimum_end, 3);
        assert_eq!(
            minimum_first_end,
            start.checked_add_days(Days::new(1)).unwrap()
        );
        let (minimum_start, minimum_remote_end) =
            request_window_bounds(start, minimum_first_end, 3).unwrap();
        assert_eq!(
            minimum_remote_end
                .signed_duration_since(minimum_start)
                .num_days(),
            3
        );
        assert!(
            request_window_bounds(
                NaiveDate::MIN,
                NaiveDate::MIN.checked_add_days(Days::new(1)).unwrap(),
                90
            )
            .is_err()
        );
        assert!(
            request_window_bounds(
                NaiveDate::MAX.checked_sub_days(Days::new(1)).unwrap(),
                NaiveDate::MAX,
                90
            )
            .is_err()
        );
        assert_eq!(utc_midnight(start), "2026-01-01T00:00:00.000Z");

        let long_end = start.checked_add_days(Days::new(3650)).unwrap();
        let long_window_end = window_end(start, long_end, 3650);
        assert_eq!(
            long_window_end,
            start.checked_add_days(Days::new(3648)).unwrap()
        );
        let (remote_start, remote_end) =
            request_window_bounds(start, long_window_end, 3650).unwrap();
        assert_eq!(
            remote_end.signed_duration_since(remote_start).num_days(),
            3650
        );
    }

    #[test]
    fn parses_offsets_nulls_zero_qc_and_real_gaps_without_filling() {
        let (connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let mut response = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        let measurements = response[0]["medicoes"].as_array_mut().unwrap();
        measurements.remove(1);
        measurements[1]["id"]["horDataHora"] =
            Value::String("2026-10-20T02:00:00.000-0300".to_owned());
        measurements[1]["horChuva"] = Value::Null;
        measurements[1]["horQChuva"] = Value::from(7.0);
        let mut end_boundary = measurements[1].clone();
        end_boundary["id"]["horDataHora"] = Value::String("2026-10-21T00:00:00.000Z".to_owned());
        measurements.push(end_boundary);
        let selected = vec![0, 1, 2];
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &all_starts(NaiveDate::from_ymd_opt(2026, 10, 20).unwrap()),
            &selected,
            NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.counts.parsed_rows, 6);
        assert_eq!(parsed.variables.len(), 3);
        assert!(
            !parsed
                .rows
                .iter()
                .any(|row| row.observed_at == "2026-10-20T04:00:00.000Z")
        );
        let rainfall = parsed
            .rows
            .iter()
            .filter(|row| row.source_unit == "mm")
            .collect::<Vec<_>>();
        assert_eq!(rainfall[0].value, Some(0.0));
        assert_eq!(rainfall[0].source_time, "2026-10-20T03:00:00.000+0000");
        assert_eq!(rainfall[0].observed_at, "2026-10-20T03:00:00.000Z");
        assert_eq!(
            rainfall[0].quality_flags,
            r#"{"source_quality":0.0,"source_quality_field":"horQChuva"}"#
        );
        assert_eq!(rainfall[1].value, None);
        assert_eq!(rainfall[1].source_time, "2026-10-20T02:00:00.000-0300");
        assert_eq!(rainfall[1].observed_at, "2026-10-20T05:00:00.000Z");
        assert!(rainfall[1].quality_flags.contains("7.0"));
        assert_eq!(
            parsed.actual_end.as_deref(),
            Some("2026-10-20T05:00:00.000Z")
        );

        let single = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &BTreeMap::from([(0, NaiveDate::from_ymd_opt(2026, 10, 20).unwrap())]),
            &[0],
            NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        assert_eq!(single.counts.parsed_rows, 2);
        assert_eq!(
            single.variables,
            BTreeSet::from(["ana_telemetry_rainfall".to_owned()])
        );
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn malformed_measurements_fail_before_staging_observations() {
        let (connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let mut response = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        response[0]["medicoes"][2]["futureField"] = Value::from("unknown");
        let result = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &all_starts(NaiveDate::from_ymd_opt(2026, 10, 20).unwrap()),
            &[0, 1, 2],
            NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        );
        assert!(result.unwrap_err().to_string().contains("futureField"));
        let mut duplicate = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        duplicate[0]["medicoes"][1] = duplicate[0]["medicoes"][0].clone();
        let result = parse_measurements(
            &connection,
            &duplicate,
            &station,
            id,
            &request_id,
            &all_starts(NaiveDate::from_ymd_opt(2026, 10, 20).unwrap()),
            &[0, 1, 2],
            NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("duplicate timestamp")
        );
        let rows: u64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn empty_window_does_not_create_observations_or_advance_latest() {
        let (mut connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let mut response = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        response[0]["medicoes"] = Value::Array(Vec::new());
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &all_starts(start),
            &[0, 1, 2],
            start,
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        let applied = apply_window(&mut connection, &request_id, &parsed).unwrap();
        assert_eq!(applied.inserted, 0);
        assert!(parsed.checked.is_empty());
        assert!(
            db::latest_for_series_identity(
                &connection,
                PROVIDER,
                STATION_TYPE,
                &station.code,
                PRODUCT,
                VARIABLES[0].code,
                VARIABLES[0].interval,
                VARIABLES[0].statistic,
                "as_published",
                "UTC",
            )
            .unwrap()
            .is_none()
        );
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn imports_upsert_revisions_and_latest_is_scoped_per_series() {
        let (mut connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let mut response = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        let starts = all_starts(start);
        let selected = vec![0, 1, 2];
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &starts,
            &selected,
            start,
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        let applied = apply_window(&mut connection, &request_id, &parsed).unwrap();
        assert_eq!(applied.inserted, 9);
        assert_eq!(applied.updated, 0);

        response[0]["medicoes"][0]["horNivelAdotado"] = Value::from(999.0);
        let revised = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &starts,
            &selected,
            start,
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        let applied = apply_window(&mut connection, &request_id, &revised).unwrap();
        assert_eq!(applied.inserted, 0);
        assert_eq!(applied.updated, 9);
        let level: f64 = connection
            .query_row(
                "SELECT o.value FROM observed_value o JOIN observed_series s ON s.series_id=o.series_id
                 WHERE s.variable_code=?1 AND o.observed_at=?2",
                rusqlite::params!["ana_telemetry_level", "2026-10-20T03:00:00.000Z"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(level, 999.0);
        let latest = db::latest_for_series_identity(
            &connection,
            PROVIDER,
            STATION_TYPE,
            &station.code,
            PRODUCT,
            VARIABLES[0].code,
            VARIABLES[0].interval,
            VARIABLES[0].statistic,
            "as_published",
            "UTC",
        )
        .unwrap()
        .unwrap();
        assert_eq!(latest, "2026-10-20T05:00:00.000Z");
        let starts =
            resolve_starts(&connection, id, &station, StartSpec::Latest, start, &[0]).unwrap();
        assert_eq!(starts[&0], start);
        let level_series = db::ensure_series_for(
            &connection,
            id,
            PRODUCT,
            VARIABLES[1].code,
            VARIABLES[1].interval,
            VARIABLES[1].statistic,
            "as_published",
            "UTC",
        )
        .unwrap();
        connection
            .execute("DELETE FROM sync_state WHERE series_id=?1", [level_series])
            .unwrap();
        assert!(resolve_starts(&connection, id, &station, StartSpec::Latest, start, &[1]).is_err());
        drop(connection);
        remove_db(&path);
    }

    #[test]
    fn failed_window_commit_rolls_back_values_and_checkpoints() {
        let (mut connection, path, request_id) = test_db();
        let station = test_station();
        let id = station_id(&connection, &station);
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let response = fixture(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ana-telemetry-65310001.json"
        ));
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            id,
            &request_id,
            &all_starts(start),
            &[0, 1, 2],
            start,
            NaiveDate::from_ymd_opt(2026, 10, 21).unwrap(),
        )
        .unwrap();
        let manifest_id = db::create_provider_manifest(
            &connection,
            &request_id,
            PROVIDER,
            PRODUCT,
            "bad-commit",
            "2026-10-20T00:00:00.000Z",
            "2026-10-21T00:00:00.000Z",
            "",
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        db::stage_batch(&mut connection, &parsed.rows).unwrap();
        let mut checked = parsed.checked.clone();
        checked[0].series_id = i64::MAX;
        assert!(
            db::apply_staged_import(
                &mut connection,
                &request_id,
                manifest_id,
                &parsed.counts,
                &parsed.coverage,
                &checked,
                parsed.actual_start.as_deref(),
                parsed.actual_end.as_deref(),
            )
            .is_err()
        );
        let rows: u64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert!(
            db::latest_for_series_identity(
                &connection,
                PROVIDER,
                STATION_TYPE,
                &station.code,
                PRODUCT,
                VARIABLES[0].code,
                VARIABLES[0].interval,
                VARIABLES[0].statistic,
                "as_published",
                "UTC",
            )
            .unwrap()
            .is_none()
        );
        drop(connection);
        remove_db(&path);
    }
}

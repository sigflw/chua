use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Days, NaiveDate, SecondsFormat, Utc};
use reqwest::{Url, blocking::Client};
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    adapters::FetchResult,
    ana_hidroweb::{self, PortalConfig, RequestRateLimiter, fetch_public_authenticated_json},
    db::{self, CheckedCoverage, ImportCounts, StagedObservation, Station, Variable},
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
        code: "rain",
        unit: "mm",
        interval: "as_published",
        statistic: "as_published",
        description: "Precipitation",
    },
    Variable {
        code: "level",
        unit: "cm",
        interval: "as_published",
        statistic: "as_published",
        description: "Water level",
    },
    Variable {
        code: "flow",
        unit: "m3/s",
        interval: "as_published",
        statistic: "as_published",
        description: "Discharge",
    },
];

const MEASUREMENTS: [(&str, &str, &str); 3] = [
    ("horChuva", "horQChuva", "rain"),
    ("horNivelAdotado", "horQNivelAdotado", "level"),
    ("horVazao", "horQVazao", "flow"),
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
    checked: Vec<CheckedCoverage>,
    counts: ImportCounts,
    variables: BTreeSet<String>,
    available_through: BTreeMap<String, NaiveDate>,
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
    refresh: bool,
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
    let today = db::today(connection)?;
    let end = if end_arg.eq_ignore_ascii_case("now") {
        today
    } else {
        parse_date(end_arg, "--end")?
    };
    let end_exclusive = end
        .checked_add_days(Days::new(1))
        .context("--end date cannot be advanced to the next database-timezone midnight")?;
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current database-timezone date {today}"
    );
    if let StartSpec::Date(start) = start_spec {
        ensure!(start <= end, "resolved start {start} is after end {end}");
    }
    let selected_variables = parse_variables(variables_arg)?;

    db::seed_variables(connection, &VARIABLES)?;

    let client = ana_hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, request_id, &mut limiter)?;
    let catalog = match requested_stations.as_deref() {
        Some(codes) => {
            let mut stations = Vec::new();
            for code in codes {
                stations.extend(catalog_stations(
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
        None => catalog_stations(&client, &portal, request_id, &mut limiter, API, None)?,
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
        let station_number = store_station(connection, catalog_station)?;
        variables.extend(
            selected_variables
                .iter()
                .map(|index| VARIABLES[*index].code.to_owned()),
        );
        let starts = match resolve_starts(
            connection,
            &station_number,
            catalog_station,
            start_spec,
            end_exclusive,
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
            &station_number,
            &starts,
            &selected_variables,
            request_window_days,
            end_exclusive,
            refresh,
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
            region: None,
            uf: text_field(object, "nomeEstado"),
            latitude,
            longitude,
            elevation_m,
            founded_on: None,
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

fn store_station(connection: &Connection, station: &CatalogStation) -> Result<String> {
    db::store_station_for(
        connection,
        PROVIDER,
        STATION_TYPE,
        PRODUCT,
        &station.station,
    )
}

fn resolve_starts(
    connection: &Connection,
    station_number: impl AsRef<str>,
    station: &CatalogStation,
    start_spec: StartSpec,
    end_exclusive: NaiveDate,
    selected_variables: &[usize],
) -> Result<BTreeMap<usize, NaiveDate>> {
    let station_number = station_number.as_ref();
    let mut starts = BTreeMap::new();
    for index in selected_variables {
        let variable = VARIABLES[*index];
        db::ensure_station_variable(
            connection,
            station_number,
            variable.code,
            variable.interval,
            variable.statistic,
        )?;
        let start = match start_spec {
            StartSpec::Date(date) => date,
            StartSpec::Latest => {
                let latest = db::latest_coverage_end(connection, station_number, variable.code)?
                .with_context(|| {
                    format!(
                        "--start latest has no successful ANA telemetry synchronization state for {}/{}",
                        station.code, variable.code
                    )
                })?;
                checkpoint_date(&latest)?
            }
        };
        let start = start.min(end_exclusive);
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
    station_number: impl AsRef<str>,
    starts: &BTreeMap<usize, NaiveDate>,
    selected_variables: &[usize],
    request_window_days: u64,
    end_exclusive: NaiveDate,
    refresh: bool,
    total_counts: &mut ImportCounts,
    used_variables: &mut BTreeSet<String>,
    available_through: &mut BTreeMap<String, NaiveDate>,
    completed_any: &mut bool,
) -> Result<()> {
    let station_number = station_number.as_ref();
    let gaps_by_variable = uncovered_gaps(
        connection,
        station_number,
        starts,
        selected_variables,
        end_exclusive,
        refresh,
    )?;
    let windows = gap_request_windows(&gaps_by_variable, request_window_days)?;
    for (window_start, window_end) in windows {
        let (remote_start, remote_end) =
            request_window_bounds(window_start, window_end, request_window_days)?;
        let requested_start = db_midnight_utc(connection, remote_start)?;
        let requested_end = db_midnight_utc(connection, remote_end)?;
        let url = request_url(api, &station.id, &requested_start, &requested_end)?;
        let body = fetch_public_authenticated_json(
            client,
            portal,
            request_id,
            limiter,
            url.as_str(),
            MAX_RESPONSE_BYTES,
            "retrieving ANA telemetry measurements",
        )?;
        let response: Value = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(error) => return Err(error).context("ANA telemetry response is invalid JSON"),
        };
        db::clear_staging(connection)?;
        let parsed = match parse_measurements(
            connection,
            &response,
            station,
            station_number,
            request_id,
            starts,
            &gaps_by_variable,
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
                return Err(error).context("validating ANA telemetry measurements");
            }
        };
        if let Err(error) = db::stage_batch(connection, &parsed.rows) {
            db::clear_staging(connection)?;
            return Err(error).context("staging ANA telemetry measurements");
        }
        let applied = match db::apply_staged_import(connection, &parsed.counts, &parsed.checked) {
            Ok(applied) => applied,
            Err(error) => {
                db::clear_staging(connection)?;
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
    }
    Ok(())
}

fn uncovered_gaps(
    connection: &Connection,
    station_number: &str,
    starts: &BTreeMap<usize, NaiveDate>,
    selected_variables: &[usize],
    end_exclusive: NaiveDate,
    refresh: bool,
) -> Result<BTreeMap<usize, Vec<(String, String)>>> {
    let request_end_boundary = db::midnight_boundary(connection, end_exclusive)?;
    selected_variables
        .iter()
        .map(|index| {
            let variable = VARIABLES[*index];
            let start_boundary = db::midnight_boundary(connection, starts[index])?;
            let gaps = if start_boundary < request_end_boundary {
                db::uncovered_periods(
                    connection,
                    station_number,
                    variable.code,
                    &start_boundary,
                    &request_end_boundary,
                    refresh,
                )?
            } else {
                Vec::new()
            };
            Ok((*index, gaps))
        })
        .collect()
}

fn gap_request_windows(
    gaps_by_variable: &BTreeMap<usize, Vec<(String, String)>>,
    max_remote_days: u64,
) -> Result<Vec<(NaiveDate, NaiveDate)>> {
    ensure!(
        max_remote_days >= MIN_REQUEST_WINDOW_DAYS,
        "--request-window-days must be at least {MIN_REQUEST_WINDOW_DAYS}"
    );
    let mut gaps = Vec::new();
    for (start, end) in gaps_by_variable.values().flatten() {
        let start = coverage_date(start)?;
        let end = coverage_date(end)?;
        if start < end {
            gaps.push((start, end));
        }
    }
    gaps.sort_unstable();
    let mut merged = Vec::<(NaiveDate, NaiveDate)>::new();
    for (start, end) in gaps {
        if let Some((_, previous_end)) = merged.last_mut()
            && start <= *previous_end
        {
            *previous_end = (*previous_end).max(end);
        } else {
            merged.push((start, end));
        }
    }
    let mut windows = Vec::new();
    for (mut start, end) in merged {
        while start < end {
            let next = window_end(start, end, max_remote_days);
            windows.push((start, next));
            start = next;
        }
    }
    Ok(windows)
}

fn coverage_date(boundary: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(
        boundary
            .get(..10)
            .context("coverage boundary has no calendar date")?,
        "%Y-%m-%d",
    )
    .with_context(|| format!("invalid telemetry coverage boundary {boundary:?}"))
}

#[allow(clippy::too_many_arguments)]
fn parse_measurements(
    connection: &Connection,
    response: &Value,
    station: &CatalogStation,
    station_number: impl AsRef<str>,
    _request_id: &str,
    starts: &BTreeMap<usize, NaiveDate>,
    gaps_by_variable: &BTreeMap<usize, Vec<(String, String)>>,
    selected_variables: &[usize],
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<ParsedWindow> {
    let station_number = station_number.as_ref();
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
    let response_code = digit_string(
        object.get("codigoEstacao"),
        "measurement public station code",
    )?;
    ensure!(
        public_station_codes_match(&response_code, &station.code),
        "ANA telemetry response public station code {response_code} does not match catalog code {}",
        station.code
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
    let mut counts = ImportCounts::default();
    let mut checked = Vec::new();
    let window_local_start = db::midnight_boundary(connection, window_start)?;
    let window_local_end = db::midnight_boundary(connection, window_end)?;
    for index in selected_variables {
        let variable = VARIABLES[*index];
        db::ensure_station_variable(
            connection,
            station_number,
            variable.code,
            variable.interval,
            variable.statistic,
        )?;
        for (gap_start, gap_end) in &gaps_by_variable[index] {
            let start = gap_start.max(&window_local_start).clone();
            let end = gap_end.min(&window_local_end).clone();
            if start < end {
                checked.push(CheckedCoverage {
                    station_number: station_number.to_owned(),
                    variable: variable.code.to_owned(),
                    start,
                    end,
                });
            }
        }
    }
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
        parse_source_time(source_time)?;
        let normalized_observed_at = db::normalize_observed_at(connection, source_time, None)?;
        let local_date = NaiveDate::parse_from_str(&normalized_observed_at[..10], "%Y-%m-%d")?;
        let observed_at = normalized_observed_at.clone();
        if local_date < window_start || local_date >= window_end {
            continue;
        }
        ensure!(
            seen_times.insert(observed_at.clone()),
            "ANA telemetry response contains a duplicate timestamp"
        );
        for index in selected_variables {
            if local_date < starts[index]
                || !gaps_by_variable[index].iter().any(|(start, end)| {
                    start <= &normalized_observed_at && &normalized_observed_at < end
                })
            {
                continue;
            }
            let (value_field, quality_field, _) = MEASUREMENTS[*index];
            let source_value = measurement
                .get(value_field)
                .with_context(|| format!("ANA telemetry measurement has no {value_field} value"))?;
            let _quality = measurement.get(quality_field).with_context(|| {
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
            rows.push(StagedObservation {
                station_number: station_number.to_owned(),
                variable: variable.code.to_owned(),
                observed_at: normalized_observed_at.clone(),
                version: "provider_raw".to_owned(),
                value,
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
    for (index, range) in ranges {
        let (Some(first_at), Some(last_at)) = (range.first, range.last) else {
            continue;
        };
        let variable = VARIABLES[index];
        let last_date = NaiveDate::parse_from_str(&last_at[..10], "%Y-%m-%d")?;
        let _ = first_at;
        available_through.insert(variable.code.to_owned(), last_date);
    }
    Ok(ParsedWindow {
        rows,
        checked,
        counts,
        variables,
        available_through,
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

fn db_midnight_utc(connection: &Connection, date: NaiveDate) -> Result<String> {
    let local = db::midnight_boundary(connection, date)?;
    let instant = DateTime::parse_from_rfc3339(&local)?;
    Ok(instant
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Millis, true))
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
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    fn gaps(
        connection: &Connection,
        start: NaiveDate,
        end: NaiveDate,
    ) -> BTreeMap<usize, Vec<(String, String)>> {
        let range = (
            db::midnight_boundary(connection, start).unwrap(),
            db::midnight_boundary(connection, end).unwrap(),
        );
        BTreeMap::from([
            (0, vec![range.clone()]),
            (1, vec![range.clone()]),
            (2, vec![range]),
        ])
    }

    fn path() -> PathBuf {
        let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "ana-telemetry-contract-{}-{}.sqlite",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ))
    }

    fn fixture_station() -> CatalogStation {
        let catalog: Value = serde_json::from_slice(include_bytes!(
            "../../tests/fixtures/ana-telemetry-catalog-first-two.json"
        ))
        .unwrap();
        parse_catalog_station(&catalog["content"][0]).unwrap()
    }

    #[test]
    fn zero_padded_catalog_code_matches_and_preserves_requested_identity() {
        let mut station = fixture_station();
        station.code = "02753058".to_owned();
        station.station.code = station.code.clone();

        let station = station_for_requested_code(station, "2753058").unwrap();

        assert_eq!(station.code, "2753058");
        assert_eq!(station.station.code, "2753058");
        assert!(public_station_codes_match("02753058", "2753058"));
        assert!(!public_station_codes_match("02753058", "2753059"));
        assert!(station_for_requested_code(fixture_station(), "2753058").is_err());
    }

    #[test]
    fn telemetry_values_use_qualified_identity_raw_version_and_database_offset() {
        let path = path();
        let connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let station = fixture_station();
        let station_number = store_station(&connection, &station).unwrap();
        db::clear_staging(&connection).unwrap();
        let mut response: Value = serde_json::from_slice(include_bytes!(
            "../../tests/fixtures/ana-telemetry-65310001.json"
        ))
        .unwrap();
        response[0]["codigoEstacao"] = serde_json::json!("065310001");
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let starts = BTreeMap::from([(0, start), (1, start), (2, start)]);
        let gaps = gaps(&connection, start, start.succ_opt().unwrap());
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            &station_number,
            "test-run",
            &starts,
            &gaps,
            &[0, 1, 2],
            start,
            start.succ_opt().unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.rows.len(), 9);
        assert_eq!(parsed.checked.len(), 3);
        let rain = parsed
            .rows
            .iter()
            .find(|row| row.variable == "rain")
            .unwrap();
        assert_eq!(rain.station_number, "ana:65310001");
        assert_eq!(rain.version, "provider_raw");
        assert_eq!(rain.observed_at, "2026-10-20T00:00:00.000000000-03:00");
        assert_eq!(rain.value, Some(0.0));
        drop(connection);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn successful_empty_measurement_response_still_covers_selected_variables() {
        let path = path();
        let connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let station = fixture_station();
        let station_number = store_station(&connection, &station).unwrap();
        let mut response: Value = serde_json::from_slice(include_bytes!(
            "../../tests/fixtures/ana-telemetry-65310001.json"
        ))
        .unwrap();
        response[0]["medicoes"] = serde_json::json!([]);
        let start = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let starts = BTreeMap::from([(0, start), (1, start), (2, start)]);
        let gaps = gaps(&connection, start, start.succ_opt().unwrap());
        let parsed = parse_measurements(
            &connection,
            &response,
            &station,
            &station_number,
            "test-run",
            &starts,
            &gaps,
            &[0, 1, 2],
            start,
            start.succ_opt().unwrap(),
        )
        .unwrap();
        assert!(parsed.rows.is_empty());
        assert_eq!(parsed.checked.len(), 3);
        drop(connection);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn telemetry_windows_keep_padding_and_fixed_offset_api_boundaries() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let end = start.succ_opt().unwrap();
        assert_eq!(
            request_window_bounds(start, end, DEFAULT_REQUEST_WINDOW_DAYS).unwrap(),
            (start.pred_opt().unwrap(), end.succ_opt().unwrap())
        );
        assert_eq!(window_end(start, end, MIN_REQUEST_WINDOW_DAYS), end);
        let path = path();
        let connection = db::open_with_timezone(&path, Some("-03:00")).unwrap();
        assert_eq!(
            db_midnight_utc(&connection, start).unwrap(),
            "2026-01-01T03:00:00.000Z"
        );
        drop(connection);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn telemetry_request_windows_follow_uncovered_gaps_and_keep_padding() {
        let path = path();
        let connection = db::open_with_timezone(&path, Some("-03:00")).unwrap();
        let boundary = |date: NaiveDate| db::midnight_boundary(&connection, date).unwrap();
        let jan = |day| NaiveDate::from_ymd_opt(2026, 1, day).unwrap();
        let gaps = BTreeMap::from([
            (
                0,
                vec![
                    (boundary(jan(4)), boundary(jan(6))),
                    (boundary(jan(10)), boundary(jan(11))),
                ],
            ),
            (1, vec![(boundary(jan(5)), boundary(jan(7)))]),
        ]);

        let windows = gap_request_windows(&gaps, 5).unwrap();
        assert_eq!(windows, vec![(jan(4), jan(7)), (jan(10), jan(11))]);
        let padded = windows
            .iter()
            .map(|(start, end)| request_window_bounds(*start, *end, 5).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(padded, vec![(jan(3), jan(8)), (jan(9), jan(12))]);
        assert_eq!(
            db_midnight_utc(&connection, padded[0].0).unwrap(),
            "2026-01-03T03:00:00.000Z"
        );
        assert_eq!(
            db_midnight_utc(&connection, padded[0].1).unwrap(),
            "2026-01-08T03:00:00.000Z"
        );
        drop(connection);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn coverage_gaps_drive_refresh_scheduling_and_latest_noop() {
        let path = path();
        let mut connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let station = fixture_station();
        let station_number = store_station(&connection, &station).unwrap();
        db::ensure_station_variable(
            &connection,
            &station_number,
            "rain",
            "as_published",
            "as_published",
        )
        .unwrap();
        let jan = |day| NaiveDate::from_ymd_opt(2026, 1, day).unwrap();
        let covered_start = db::midnight_boundary(&connection, jan(1)).unwrap();
        let covered_end = db::midnight_boundary(&connection, jan(15)).unwrap();
        db::clear_staging(&connection).unwrap();
        db::apply_staged_import(
            &mut connection,
            &ImportCounts::default(),
            &[CheckedCoverage {
                station_number: station_number.clone(),
                variable: "rain".to_owned(),
                start: covered_start,
                end: covered_end,
            }],
        )
        .unwrap();
        let selected = [0];
        let historical = BTreeMap::from([(0, jan(1))]);
        let gaps = uncovered_gaps(
            &connection,
            &station_number,
            &historical,
            &selected,
            jan(18),
            false,
        )
        .unwrap();
        assert_eq!(
            gap_request_windows(&gaps, 30).unwrap(),
            vec![(jan(15), jan(18))]
        );

        let refreshed = uncovered_gaps(
            &connection,
            &station_number,
            &historical,
            &selected,
            jan(18),
            true,
        )
        .unwrap();
        assert_eq!(
            gap_request_windows(&refreshed, 30).unwrap(),
            vec![(jan(1), jan(18))]
        );

        let latest = db::latest_coverage_end(&connection, &station_number, "rain")
            .unwrap()
            .unwrap();
        let latest_start = BTreeMap::from([(0, checkpoint_date(&latest).unwrap())]);
        let no_op = uncovered_gaps(
            &connection,
            &station_number,
            &latest_start,
            &selected,
            jan(15),
            false,
        )
        .unwrap();
        assert!(gap_request_windows(&no_op, 30).unwrap().is_empty());
        drop(connection);
        let _ = fs::remove_file(path);
    }
}

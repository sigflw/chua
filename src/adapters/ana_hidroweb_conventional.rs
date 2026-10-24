use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate};
use csv::{ReaderBuilder, StringRecord};
use encoding_rs::WINDOWS_1252;
use reqwest::{
    blocking::Client,
    header::{self, HeaderValue},
};
use rusqlite::Connection;
use zip::ZipArchive;

use crate::{
    adapters::FetchResult,
    ana_hidroweb::{
        self, MAX_RETRY_AFTER, PortalConfig, RequestRateLimiter, fetch_public_authenticated_json,
        is_transient_status, read_bounded_response, retry_after,
    },
    db::{self, CheckedCoverage, ImportCounts, StagedObservation, Station},
};

const PROVIDER: &str = "ana";
const STATION_TYPE: &str = "conventional";
const RAIN_PRODUCT: &str = "hidroweb-conventional-chuvas-csv";
const STAGE_PRODUCT: &str = "hidroweb-conventional-cotas-csv";
const DISCHARGE_PRODUCT: &str = "hidroweb-conventional-vazoes-csv";
const API: &str = "https://www.snirh.gov.br/hidroweb/rest/api/";
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 32;
const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const STAGE_BATCH_ROWS: usize = 1_000;
const CATALOG_PAGE_SIZE: usize = 100;
const MAX_CATALOG_STATIONS: usize = 100_000;
const MAX_CATALOG_PAGES: usize = 1_000;

#[derive(Clone, Copy)]
enum StartSpec {
    Latest,
    Date(NaiveDate),
}

#[derive(Clone)]
struct VariableInfo {
    code: String,
    unit: String,
    interval: String,
    statistic: String,
    description: String,
    product: String,
    time_basis: String,
    source_column: String,
}

#[derive(Default)]
struct StreamCoverage {
    requested_rows: u64,
    available_through: Option<String>,
}

#[derive(Default)]
struct ParseSummary {
    counts: ImportCounts,
    checked: HashMap<(String, String), Vec<(String, String)>>,
    resolved_starts: BTreeMap<String, String>,
    streams: BTreeMap<String, StreamCoverage>,
    variables: BTreeSet<String>,
    warnings: Vec<String>,
    invalid_calendar_daily_values: BTreeMap<String, u64>,
}

struct SourceMetadata {
    consistency: HashMap<String, String>,
    measurement_types: HashMap<String, String>,
    stage_measurement_types: HashMap<String, String>,
    discharge_methods: HashMap<String, String>,
    daily_modes: HashMap<String, String>,
    statuses: HashMap<String, String>,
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
    downloads_dir: &Path,
    refresh: bool,
) -> Result<FetchResult> {
    ensure!(
        mode.eq_ignore_ascii_case("historical") || mode.eq_ignore_ascii_case("incremental"),
        "--mode must be historical or incremental"
    );
    let selected_stations = parse_stations(stations_arg)?;
    let all_stations = selected_stations.is_none();
    let start_spec = parse_start(start_arg)?;
    let today = db::today(connection)?;
    let end = if end_arg.eq_ignore_ascii_case("now") {
        today
    } else {
        NaiveDate::parse_from_str(end_arg, "%Y-%m-%d")
            .with_context(|| format!("invalid --end date {end_arg:?}; use YYYY-MM-DD or now"))?
    };
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current database-timezone date {today}"
    );
    let variable_filter = parse_variables(variables_arg)?;
    if let StartSpec::Date(start) = start_spec {
        ensure!(start <= end, "resolved start {start} is after end {end}");
    }

    let client = ana_hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, request_id, &mut limiter)?;
    let (stations, station_metadata) = match selected_stations {
        Some(stations) => (stations, HashMap::new()),
        None => {
            let catalog = catalog_stations(&client, &portal, request_id, &mut limiter, API)?;
            let metadata = catalog
                .iter()
                .cloned()
                .map(|station| (station.code.clone(), station))
                .collect();
            let stations = catalog.into_iter().map(|station| station.code).collect();
            (stations, metadata)
        }
    };
    fs::create_dir_all(downloads_dir)
        .with_context(|| format!("creating download directory {}", downloads_dir.display()))?;

    let mut counts = ImportCounts::default();
    let mut variables = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut artifacts = Vec::new();
    let mut failures = Vec::new();

    for station_code in &stations {
        let has_gaps = match station_gap_result(
            station_code,
            station_has_gaps(
                connection,
                station_code,
                start_spec,
                end,
                variable_filter.as_ref(),
                refresh,
            ),
            all_stations,
            &mut failures,
        )? {
            Some(has_gaps) => has_gaps,
            None => continue,
        };
        if !has_gaps {
            artifacts.push(station_code.clone());
            variables.extend(
                variable_filter
                    .as_ref()
                    .into_iter()
                    .flat_map(|filter| filter.iter().cloned()),
            );
            continue;
        }
        let artifact = match download_station(
            &client,
            &portal,
            request_id,
            station_code,
            downloads_dir,
            &mut limiter,
        ) {
            Ok(artifact) => artifact,
            Err(error) if all_stations => {
                failures.push(format!("{station_code}: {error:#}"));
                continue;
            }
            Err(error) => return Err(error),
        };
        db::clear_staging(connection)?;

        let parsed = match parse_archive(
            connection,
            &artifact.path,
            artifact.size,
            station_code,
            station_metadata.get(station_code),
            start_spec,
            end,
            variable_filter.as_ref(),
            refresh,
        ) {
            Ok(parsed) => parsed,
            Err(error) => {
                remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
                if all_stations {
                    db::clear_staging(connection)?;
                    failures.push(format!("{station_code}: {error:#}"));
                    continue;
                }
                return Err(error).with_context(|| format!("parsing ANA station {station_code}"));
            }
        };
        warnings.extend(station_warnings(
            station_code,
            mode,
            start_spec,
            end,
            &parsed,
        ));
        variables.extend(parsed.variables.iter().cloned());
        warnings.extend(parsed.warnings.iter().cloned());
        let checked = parsed
            .checked
            .into_iter()
            .flat_map(|((station_number, variable), ranges)| {
                ranges.into_iter().map(move |(start, end)| CheckedCoverage {
                    station_number: station_number.clone(),
                    variable: variable.clone(),
                    start,
                    end,
                })
            })
            .collect::<Vec<_>>();
        let mut station_counts = parsed.counts;
        station_counts.fetched_bytes = artifact.size;
        let applied = match db::apply_staged_import(connection, &station_counts, &checked) {
            Ok(applied) => applied,
            Err(error) => {
                remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
                return Err(error).context("committing ANA observations and synchronization state");
            }
        };
        add_counts(&mut counts, &applied);
        artifacts.push(station_code.clone());
        remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
    }

    if let Some(filter) = variable_filter {
        for missing in filter
            .iter()
            .filter(|variable| !variables.contains(*variable))
        {
            warnings.push(format!(
                "requested ANA variable {missing} was not present in the selected station exports"
            ));
        }
    }
    let mut variables = variables.into_iter().collect::<Vec<_>>();
    variables.sort();
    warnings.sort();
    warnings.dedup();
    failures.sort();
    Ok(FetchResult {
        years: Vec::new(),
        stations: artifacts.len(),
        end: end.format("%Y-%m-%d").to_string(),
        variables,
        artifacts,
        counts,
        warnings,
        failures,
    })
}

fn station_has_gaps(
    connection: &Connection,
    station_code: &str,
    start_spec: StartSpec,
    end: NaiveDate,
    variable_filter: Option<&HashSet<String>>,
    refresh: bool,
) -> Result<bool> {
    let station_number = format!("ana:{station_code}");
    let variables = variable_filter.cloned().unwrap_or_else(|| {
        ["rain", "level", "flow"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    });
    let mut variables = variables.into_iter().collect::<Vec<_>>();
    variables.sort();
    for variable in &variables {
        let registered: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM station_variables WHERE station_number=?1 AND variable=?2)",
            rusqlite::params![station_number, variable],
            |row| row.get(0),
        )?;
        if registered {
            db::ensure_station_variable_with_definition(
                connection,
                &station_number,
                variable,
                "daily",
                "as_published",
                "",
            )?;
        }
    }
    let end_boundary = db::midnight_boundary(
        connection,
        end.succ_opt().context("end date cannot be advanced")?,
    )?;
    let mut has_gaps = false;
    for variable in variables {
        let start = match start_spec {
            StartSpec::Date(date) => date,
            StartSpec::Latest => {
                let latest = db::latest_coverage_end(connection, &station_number, &variable)?
                    .with_context(|| format!("--start latest has no successful ANA coverage for {station_code}/{variable}"))?;
                checkpoint_date(&latest)?
                    .min(end.succ_opt().context("end date cannot be advanced")?)
            }
        };
        let start_boundary = db::midnight_boundary(connection, start)?;
        if start_boundary < end_boundary
            && !db::uncovered_periods(
                connection,
                &station_number,
                &variable,
                &start_boundary,
                &end_boundary,
                refresh,
            )?
            .is_empty()
        {
            has_gaps = true;
        }
    }
    Ok(has_gaps)
}

fn station_gap_result(
    station_code: &str,
    result: Result<bool>,
    all_stations: bool,
    failures: &mut Vec<String>,
) -> Result<Option<bool>> {
    match result {
        Ok(has_gaps) => Ok(Some(has_gaps)),
        Err(error) if all_stations => {
            failures.push(format!("{station_code}: {error:#}"));
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct DownloadedStation {
    path: PathBuf,
    size: u64,
}

fn remove_downloaded_archive(path: &Path, station_code: &str, warnings: &mut Vec<String>) {
    if let Err(error) = fs::remove_file(path) {
        warnings.push(format!(
            "could not remove temporary ANA archive for station {station_code}: {error}"
        ));
    }
}

fn parse_stations(value: &str) -> Result<Option<Vec<String>>> {
    if value.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let mut stations = Vec::new();
    let mut seen = HashSet::new();
    for station in value.split(',').map(str::trim) {
        ensure!(
            !station.is_empty()
                && station.len() <= 20
                && station.bytes().all(|byte| byte.is_ascii_digit()),
            "ANA station codes must be comma-separated numeric codes"
        );
        ensure!(
            seen.insert(station.to_owned()),
            "duplicate ANA station code {station}"
        );
        stations.push(station.to_owned());
    }
    ensure!(
        !stations.is_empty(),
        "at least one ANA station code is required"
    );
    Ok(Some(stations))
}

fn parse_start(value: &str) -> Result<StartSpec> {
    if value.eq_ignore_ascii_case("latest") {
        Ok(StartSpec::Latest)
    } else {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(StartSpec::Date)
            .with_context(|| format!("invalid --start date {value:?}; use YYYY-MM-DD or latest"))
    }
}

fn parse_variables(value: &str) -> Result<Option<HashSet<String>>> {
    if value.eq_ignore_ascii_case("all") {
        return Ok(Some(
            ["rain", "level", "flow"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ));
    }
    let mut variables = HashSet::new();
    for variable in value.split(',').map(str::trim) {
        ensure!(
            !variable.is_empty()
                && variable
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
            "ANA variables must be comma-separated canonical variable codes or all"
        );
        ensure!(
            variables.insert(variable.to_owned()),
            "duplicate ANA variable {variable}"
        );
        ensure!(
            ["rain", "level", "flow"].contains(&variable),
            "ANA conventional supports only rain, level, and flow; {variable:?} is unsupported"
        );
    }
    ensure!(
        !variables.is_empty(),
        "at least one ANA variable is required"
    );
    Ok(Some(variables))
}

fn catalog_stations(
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    api: &str,
) -> Result<Vec<Station>> {
    let mut stations = Vec::new();
    let mut seen = HashSet::new();
    let mut expected_total = None;
    let mut expected_pages = None;
    for page in 0..MAX_CATALOG_PAGES {
        let url = format!("{api}dadosHistoricos?page={page}&size={CATALOG_PAGE_SIZE}");
        let body = fetch_public_authenticated_json(
            client,
            portal,
            request_id,
            limiter,
            &url,
            4 * 1024 * 1024,
            "loading ANA's public conventional-station catalog",
        )?;
        let value: serde_json::Value = serde_json::from_slice(&body)
            .context("ANA public station catalog returned invalid JSON")?;
        let object = value
            .as_object()
            .context("ANA public station catalog response is not a paginated object")?;
        let content = object
            .get("content")
            .and_then(serde_json::Value::as_array)
            .context("ANA public station catalog page has no content array")?;
        let number = object
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page number is missing")?;
        let size = object
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page size is missing")?;
        let number_of_elements = object
            .get("numberOfElements")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page element count is missing")?;
        let total = object
            .get("totalElements")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog total element count is missing")?;
        let total_pages = object
            .get("totalPages")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog total page count is missing")?;
        let last = object
            .get("last")
            .and_then(serde_json::Value::as_bool)
            .context("ANA public station catalog last-page flag is missing")?;
        ensure!(
            number == page as u64,
            "ANA public station catalog returned an unexpected page number"
        );
        ensure!(
            size == CATALOG_PAGE_SIZE as u64,
            "ANA public station catalog changed its page size"
        );
        ensure!(
            content.len() as u64 == number_of_elements,
            "ANA public station catalog page count does not match its content"
        );
        ensure!(
            total <= MAX_CATALOG_STATIONS as u64,
            "ANA public station catalog exceeds the configured station-count limit"
        );
        let expected_page_count = total.div_ceil(CATALOG_PAGE_SIZE as u64);
        ensure!(
            total_pages == expected_page_count && total_pages <= MAX_CATALOG_PAGES as u64,
            "ANA public station catalog page count is inconsistent or exceeds its limit"
        );
        ensure!(
            last == (page as u64 + 1 == total_pages),
            "ANA public station catalog last-page flag is inconsistent"
        );
        if let Some(expected) = expected_total {
            ensure!(
                expected == total,
                "ANA public station catalog changed while pages were being read"
            );
        }
        if let Some(expected) = expected_pages {
            ensure!(
                expected == total_pages,
                "ANA public station catalog page count changed while pages were being read"
            );
        }
        expected_total = Some(total);
        expected_pages = Some(total_pages);
        for entry in content {
            let object = entry
                .as_object()
                .context("ANA public station catalog item is not an object")?;
            let identifier = object
                .get("id")
                .context("ANA public station catalog item has no station id")?;
            let station = identifier
                .as_str()
                .map(str::to_owned)
                .or_else(|| identifier.as_u64().map(|number| number.to_string()))
                .context("ANA public station catalog id is not a string or integer")?;
            ensure!(
                !station.is_empty()
                    && station.len() <= 20
                    && station.bytes().all(|byte| byte.is_ascii_digit()),
                "ANA public station catalog contains an invalid station id"
            );
            ensure!(
                seen.insert(station.clone()),
                "ANA public station catalog contains a duplicate station id"
            );
            stations.push(Station {
                code: station,
                name: catalog_text(object.get("nome")),
                municipality: catalog_text(object.get("nomeMunicipio")),
                region: None,
                uf: catalog_text(object.get("nomeEstado"))
                    .and_then(|name| state_abbreviation(&name)),
                latitude: catalog_number(object.get("latitude")),
                longitude: catalog_number(object.get("longitude")),
                elevation_m: catalog_number(object.get("altitude")),
                founded_on: None,
            });
        }
        if last {
            break;
        }
    }
    ensure!(
        expected_total.is_some_and(|expected| stations.len() as u64 == expected),
        "ANA public station catalog ended before all declared stations were read"
    );
    ensure!(!stations.is_empty(), "ANA public station catalog is empty");
    Ok(stations)
}

fn catalog_text(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn catalog_number(value: Option<&serde_json::Value>) -> Option<f64> {
    let number = value.and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
    })?;
    number.is_finite().then_some(number)
}

fn state_abbreviation(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Some(trimmed.to_ascii_uppercase());
    }
    let abbreviation = match trimmed.to_ascii_lowercase().as_str() {
        "acre" => "AC",
        "alagoas" => "AL",
        "amapá" | "amapa" => "AP",
        "amazonas" => "AM",
        "bahia" => "BA",
        "ceará" | "ceara" => "CE",
        "distrito federal" => "DF",
        "espírito santo" | "espirito santo" => "ES",
        "goiás" | "goias" => "GO",
        "maranhão" | "maranhao" => "MA",
        "mato grosso" => "MT",
        "mato grosso do sul" => "MS",
        "minas gerais" => "MG",
        "pará" | "para" => "PA",
        "paraíba" | "paraiba" => "PB",
        "paraná" | "parana" => "PR",
        "pernambuco" => "PE",
        "piauí" | "piaui" => "PI",
        "rio de janeiro" => "RJ",
        "rio grande do norte" => "RN",
        "rio grande do sul" => "RS",
        "rondônia" | "rondonia" => "RO",
        "roraima" => "RR",
        "santa catarina" => "SC",
        "são paulo" | "sao paulo" => "SP",
        "sergipe" => "SE",
        "tocantins" => "TO",
        _ => return None,
    };
    Some(abbreviation.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn download_station(
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    station_code: &str,
    downloads_dir: &Path,
    limiter: &mut RequestRateLimiter,
) -> Result<DownloadedStation> {
    let mut url = format!("{API}documento/download/files");
    url.push_str("?codigoestacao=");
    url.push_str(station_code);
    url.push_str("&tipodocumento=csv&forcenewfiles=N");
    let file_name = format!("ana-{request_id}-{station_code}.zip");
    let path = downloads_dir.join(&file_name);
    let partial_path = downloads_dir.join(format!("{file_name}.part"));
    for attempt_number in 1..=3 {
        limiter.wait();
        let authorization = portal.authorization()?;
        let response = match client
            .get(&url)
            .header(
                header::AUTHORIZATION,
                HeaderValue::from_str(&authorization)?,
            )
            .header("HidroWeb-Front", HeaderValue::from_str(&authorization)?)
            .header(header::CONTENT_TYPE, "application/json")
            .send()
        {
            Ok(response) => response,
            Err(_) => {
                eprintln!(
                    "request={request_id} station={station_code} ANA archive attempt={attempt_number} transport_error"
                );
                if attempt_number < 3 {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!(
                    "downloading ANA station {station_code} archive failed: public endpoint transport error"
                );
            }
        };
        let status = response.status();
        if is_transient_status(status) {
            let delay = retry_after(&response)
                .unwrap_or_else(|| Duration::from_secs(attempt_number as u64));
            let message = format!("transient HTTP status {}", status.as_u16());
            eprintln!(
                "request={request_id} station={station_code} ANA archive attempt={attempt_number} status={} retrying",
                status.as_u16()
            );
            if attempt_number < 3 {
                if delay > MAX_RETRY_AFTER {
                    let message = "public ANA endpoint requested Retry-After longer than five minutes; not retrying";
                    bail!("downloading ANA station {station_code} archive failed: {message}");
                }
                thread::sleep(delay);
                continue;
            }
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        if !status.is_success() {
            let message = format!("HTTP status {}", status.as_u16());
            eprintln!(
                "request={request_id} station={station_code} ANA archive attempt={attempt_number} status={}",
                status.as_u16()
            );
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        let expected_size = response.content_length();
        if expected_size.is_some_and(|size| size > MAX_DOWNLOAD_BYTES) {
            let message = format!(
                "response exceeds the {}-byte download limit",
                MAX_DOWNLOAD_BYTES
            );
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        let body = match read_bounded_response(response, MAX_DOWNLOAD_BYTES) {
            Ok(body) => body,
            Err(error) => {
                let message =
                    "response exceeded the download limit or ended before its declared length";
                eprintln!(
                    "request={request_id} station={station_code} ANA archive attempt={attempt_number} response_error={message}"
                );
                if attempt_number < 3 && error.retryable() {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!("downloading ANA station {station_code} archive failed: {message}");
            }
        };
        let write_result = (|| -> Result<()> {
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial_path)
                .with_context(|| {
                    format!("creating temporary ANA archive {}", partial_path.display())
                })?;
            output.write_all(&body)?;
            output.sync_all()?;
            drop(output);
            fs::rename(&partial_path, &path)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&partial_path);
            return Err(error);
        }
        return Ok(DownloadedStation {
            path,
            size: body.len() as u64,
        });
    }
    unreachable!("the bounded ANA direct download loop always returns or fails")
}

#[allow(clippy::too_many_arguments)]
fn parse_archive(
    connection: &mut Connection,
    path: &Path,
    archive_size: u64,
    station_code: &str,
    station_metadata: Option<&Station>,
    start_spec: StartSpec,
    end: NaiveDate,
    variable_filter: Option<&HashSet<String>>,
    refresh: bool,
) -> Result<ParseSummary> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    ensure!(!archive.is_empty(), "ANA archive contains no files");
    ensure!(
        archive.len() <= MAX_ZIP_ENTRIES,
        "ANA archive exceeds the entry-count limit"
    );
    let mut station = station_metadata.cloned().unwrap_or_else(|| Station {
        code: station_code.to_owned(),
        name: None,
        municipality: None,
        region: None,
        uf: None,
        latitude: None,
        longitude: None,
        elevation_m: None,
        founded_on: None,
    });
    station.code = station_code.to_owned();
    let station_number = db::store_station_for(
        connection,
        PROVIDER,
        STATION_TYPE,
        "hidroweb-conventional-csv",
        &station,
    )?;
    let mut summary = ParseSummary::default();
    summary.counts.fetched_bytes = archive_size;
    let mut state = ParseState {
        connection,
        station_code,
        station_number,
        start_spec,
        end,
        variable_filter,
        refresh,
        summary: &mut summary,
        series: HashMap::new(),
        staged: Vec::new(),
    };
    let mut names = HashSet::new();
    let mut uncompressed_total = 0_u64;
    let mut unparsed_products = Vec::new();
    let mut parsed_products = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        ensure!(
            !name.contains('/')
                && !name.contains('\\')
                && name.starts_with(&format!("{station_code}_"),),
            "ANA archive contains an unexpected entry name"
        );
        ensure!(
            names.insert(name.clone()),
            "ANA archive contains a duplicate entry"
        );
        let product = if name == format!("{station_code}_Chuvas.csv") {
            Some(RAIN_PRODUCT)
        } else if name == format!("{station_code}_Cotas.csv") {
            Some(STAGE_PRODUCT)
        } else if name == format!("{station_code}_Vazoes.csv") {
            Some(DISCHARGE_PRODUCT)
        } else if [
            "Clima.csv",
            "ResumoDescarga.csv",
            "Sedimentos.csv",
            "QualAgua.csv",
            "CurvaDescarga.csv",
            "PerfilTransversal.csv",
        ]
        .iter()
        .any(|suffix| name == format!("{station_code}_{suffix}"))
        {
            unparsed_products.push(name.clone());
            None
        } else {
            bail!("ANA station export contains an unknown source file {name:?}");
        };
        let declared = entry.size();
        ensure!(
            declared <= MAX_CSV_BYTES,
            "ANA CSV exceeds the decompressed-file limit"
        );
        uncompressed_total = uncompressed_total.saturating_add(declared);
        ensure!(
            uncompressed_total <= MAX_ARCHIVE_UNCOMPRESSED_BYTES,
            "ANA archive exceeds the total decompressed-byte limit"
        );
        let content = read_zip_entry(&mut entry, MAX_CSV_BYTES)?;
        ensure!(
            content.len() as u64 == declared,
            "ANA CSV ended before its declared decompressed size"
        );
        if let Some(product) = product {
            parsed_products += 1;
            parse_csv_file(&mut state, &name, product, &content)?;
        }
    }
    ensure!(
        parsed_products > 0,
        "ANA archive contains no supported observation products; known files present: {}",
        unparsed_products.join(", ")
    );
    let invalid_calendar_values = state.summary.invalid_calendar_daily_values.clone();
    for (product, count) in invalid_calendar_values {
        state.summary.warnings.push(format!(
            "ANA station {station_code}: {count} nonempty daily fields in {product} fell outside their calendar month and were omitted because no matching date exists; source status flags were validated but not reinterpreted."
        ));
    }
    db::stage_batch(state.connection, &state.staged)?;
    drop(state);
    if !unparsed_products.is_empty() {
        summary.warnings.push(format!(
            "ANA station {station_code}: source product files were not imported: {}. Conventional imports support only daily rainfall, level, and discharge fields from Chuvas, Cotas, and Vazoes.",
            unparsed_products.join(", ")
        ));
    }
    Ok(summary)
}

fn read_zip_entry<R: Read>(entry: &mut zip::read::ZipFile<'_, R>, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut bounded = entry.take(limit + 1);
    bounded.read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "ANA CSV exceeds the decompressed-file limit"
    );
    Ok(bytes)
}

struct SeriesState {
    version: String,
}

struct ParseState<'a> {
    connection: &'a mut Connection,
    station_code: &'a str,
    station_number: String,
    start_spec: StartSpec,
    end: NaiveDate,
    variable_filter: Option<&'a HashSet<String>>,
    refresh: bool,
    summary: &'a mut ParseSummary,
    series: HashMap<String, SeriesState>,
    staged: Vec<StagedObservation>,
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
        state.summary.counts.parsed_rows += 1;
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
        if row_number.is_multiple_of(STAGE_BATCH_ROWS as u64) {
            db::stage_batch(state.connection, &state.staged)?;
            state.staged.clear();
        }
    }
    register_product_gaps(state, product)?;
    Ok(())
}

fn register_product_gaps(state: &mut ParseState<'_>, product: &str) -> Result<()> {
    let (variable, unit, description) = match product {
        RAIN_PRODUCT => ("rain", "mm", "Precipitation"),
        STAGE_PRODUCT => ("level", "cm", "Water level"),
        DISCHARGE_PRODUCT => ("flow", "m3/s", "Discharge"),
        _ => return Ok(()),
    };
    if state
        .variable_filter
        .is_some_and(|selected| !selected.contains(variable))
    {
        return Ok(());
    }
    db::seed_variable(state.connection, variable, unit, description)?;
    db::ensure_station_variable_with_definition(
        state.connection,
        &state.station_number,
        variable,
        "daily",
        "as_published",
        "",
    )?;
    let end_exclusive = state
        .end
        .succ_opt()
        .context("end date cannot be advanced")?;
    let requested_start = match state.start_spec {
        StartSpec::Date(start) => start,
        StartSpec::Latest => {
            db::latest_coverage_end(state.connection, &state.station_number, variable)?
                .with_context(|| {
                    format!(
                        "--start latest has no successful ANA coverage for {}/{variable}",
                        state.station_code
                    )
                })
                .and_then(|latest| checkpoint_date(&latest))?
        }
    }
    .min(end_exclusive);
    let start = db::midnight_boundary(state.connection, requested_start)?;
    let end = db::midnight_boundary(state.connection, end_exclusive)?;
    if start >= end {
        return Ok(());
    }
    let gaps = db::uncovered_periods(
        state.connection,
        &state.station_number,
        variable,
        &start,
        &end,
        state.refresh,
    )?;
    state
        .summary
        .checked
        .insert((state.station_number.clone(), variable.to_owned()), gaps);
    state.summary.variables.insert(variable.to_owned());
    if !state
        .summary
        .streams
        .keys()
        .any(|key| key.starts_with(&format!("{}/{variable} consistency=", state.station_code)))
    {
        state
            .summary
            .streams
            .entry(format!("{}/{variable}", state.station_code))
            .or_default();
    }
    Ok(())
}

fn decode_csv(bytes: &[u8]) -> Result<String> {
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
        time_basis: "date_only".to_owned(),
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
    let time_basis = if hour.is_some() {
        "source_wall_time"
    } else {
        "date_only"
    };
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
        time_basis: time_basis.to_owned(),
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
    mut info: VariableInfo,
    consistency: &str,
    observed_at: &str,
    date: NaiveDate,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
) -> Result<()> {
    validate_status(raw_status, metadata)?;
    let measurement_definition = format!(
        "source_code={};time_basis={};source_column={}",
        info.code, info.time_basis, info.source_column
    );
    info.code = match info.product.as_str() {
        RAIN_PRODUCT => "rain".to_owned(),
        STAGE_PRODUCT => "level".to_owned(),
        DISCHARGE_PRODUCT => "flow".to_owned(),
        _ => bail!("unsupported ANA daily product"),
    };
    info.interval = "daily".to_owned();
    info.description = match info.code.as_str() {
        "rain" => "Precipitation".to_owned(),
        "level" => "Water level".to_owned(),
        "flow" => "Discharge".to_owned(),
        _ => unreachable!(),
    };
    if state
        .variable_filter
        .is_some_and(|filter| !filter.contains(&info.code))
    {
        return Ok(());
    }
    db::seed_variable(state.connection, &info.code, &info.unit, &info.description)?;
    db::ensure_station_variable_with_definition(
        state.connection,
        &state.station_number,
        &info.code,
        &info.interval,
        "as_published",
        "",
    )?;
    let requested_start = match state.start_spec {
        StartSpec::Date(date) => date,
        StartSpec::Latest => {
            let latest =
                db::latest_coverage_end(state.connection, &state.station_number, &info.code)?
                    .with_context(|| {
                        format!(
                            "--start latest has no successful ANA coverage for {}/{}",
                            state.station_code, info.code
                        )
                    })?;
            checkpoint_date(&latest)?
        }
    }
    .min(
        state
            .end
            .succ_opt()
            .context("end date cannot be advanced")?,
    );
    let scope_start = db::midnight_boundary(state.connection, requested_start)?;
    let scope_end = db::midnight_boundary(
        state.connection,
        state
            .end
            .succ_opt()
            .context("end date cannot be advanced")?,
    )?;
    if scope_start >= scope_end {
        return Ok(());
    }
    let gaps = db::uncovered_periods(
        state.connection,
        &state.station_number,
        &info.code,
        &scope_start,
        &scope_end,
        state.refresh,
    )?;
    let row_start = db::midnight_boundary(state.connection, date)?;
    let row_end = db::midnight_boundary(
        state.connection,
        date.succ_opt()
            .context("observation date cannot be advanced")?,
    )?;
    if !gaps
        .iter()
        .any(|(start, end)| start < &row_end && end > &row_start)
    {
        return Ok(());
    }
    let value = parse_value(raw_value)?;
    state.summary.variables.insert(info.code.clone());
    let cache_key = format!(
        "{}|{}|{}|{}|{}",
        info.code, consistency, info.interval, info.statistic, measurement_definition
    );
    if !state.series.contains_key(&cache_key) {
        db::ensure_station_variable_with_definition(
            state.connection,
            &state.station_number,
            &info.code,
            &info.interval,
            &info.statistic,
            &measurement_definition,
        )?;
        state.summary.resolved_starts.insert(
            format!(
                "{}/{}/consistency={}",
                state.station_code, info.code, consistency
            ),
            requested_start.format("%Y-%m-%d").to_string(),
        );
        state.series.insert(
            cache_key.clone(),
            SeriesState {
                version: if consistency == "2" {
                    "provider_curated".to_owned()
                } else {
                    "provider_raw".to_owned()
                },
            },
        );
    }
    let series = state.series.get(&cache_key).expect("series was registered");
    let stream_key = format!(
        "{}/{}/consistency={}",
        state.station_code, info.code, consistency
    );
    let stream = state.summary.streams.entry(stream_key).or_default();
    let available_through = date.format("%Y-%m-%d").to_string();
    if stream
        .available_through
        .as_ref()
        .is_none_or(|current| available_through > *current)
    {
        stream.available_through = Some(available_through);
    }
    if date <= state.end {
        stream.requested_rows += 1;
        state
            .summary
            .checked
            .entry((state.station_number.clone(), info.code.clone()))
            .or_insert_with(|| gaps.clone());
        state.staged.push(StagedObservation {
            station_number: state.station_number.clone(),
            variable: info.code.clone(),
            observed_at: db::normalize_observed_at(state.connection, observed_at, None)?,
            version: series.version.clone(),
            value,
        });
        if state.staged.len() >= STAGE_BATCH_ROWS {
            db::stage_batch(state.connection, &state.staged)?;
            state.staged.clear();
        }
    }
    Ok(())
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
    if !raw_value.trim().is_empty() {
        state.summary.counts.rejected += 1;
        *state
            .summary
            .invalid_calendar_daily_values
            .entry(product.to_owned())
            .or_default() += 1;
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

fn checkpoint_date(value: &str) -> Result<NaiveDate> {
    let date = value
        .get(..10)
        .context("ANA synchronization boundary is not a date or source-wall timestamp")?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .with_context(|| format!("invalid ANA synchronization boundary {value:?}"))
}

fn station_warnings(
    station_code: &str,
    mode: &str,
    start_spec: StartSpec,
    end: NaiveDate,
    summary: &ParseSummary,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let no_coverage = summary
        .streams
        .iter()
        .filter(|(_, coverage)| coverage.requested_rows == 0)
        .map(|(stream, _)| stream.clone())
        .collect::<Vec<_>>();
    if !no_coverage.is_empty() {
        warnings.push(format!(
            "ANA station {station_code}: no source rows overlapped the requested interval for {} selected series; the successfully checked archive scope is still recorded as covered. Examples: {}",
            no_coverage.len(),
            no_coverage.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    let stale = summary
        .streams
        .iter()
        .filter_map(|(stream, coverage)| {
            let through = coverage.available_through.as_deref()?;
            checkpoint_date(through)
                .ok()
                .filter(|date| *date < end)
                .map(|_| format!("{stream} through {through}"))
        })
        .collect::<Vec<_>>();
    if !stale.is_empty() {
        warnings.push(format!(
            "ANA station {station_code}: source observations end before requested end {end} for {} selected series; the checked archive scope is still recorded as covered. This can reflect publication lag or ended station reporting. Examples: {}",
            stale.len(),
            stale.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    if mode.eq_ignore_ascii_case("incremental") {
        let mut long_streams = Vec::new();
        match start_spec {
            StartSpec::Date(start) => {
                let days = end.signed_duration_since(start).num_days();
                if days > 60 {
                    long_streams.extend(
                        summary
                            .streams
                            .keys()
                            .map(|stream| format!("{stream} ({days} days)")),
                    );
                }
            }
            StartSpec::Latest => {
                for (stream, start) in &summary.resolved_starts {
                    let Some((station, rest)) = stream.split_once('/') else {
                        continue;
                    };
                    if station != station_code {
                        continue;
                    }
                    let Ok(start) = NaiveDate::parse_from_str(start, "%Y-%m-%d") else {
                        continue;
                    };
                    let days = end.signed_duration_since(start).num_days();
                    if days > 60 {
                        long_streams.push(format!("{station}/{rest} ({days} days)"));
                    }
                }
            }
        }
        if !long_streams.is_empty() {
            warnings.push(format!(
                "ANA incremental request spans more than 60 elapsed days for {} selected series; retrieval may be large. Examples: {}",
                long_streams.len(),
                long_streams.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    warnings
}

fn add_counts(total: &mut ImportCounts, current: &ImportCounts) {
    total.parsed_rows += current.parsed_rows;
    total.inserted += current.inserted;
    total.updated += current.updated;
    total.missing += current.missing;
    total.rejected += current.rejected;
    total.fetched_bytes += current.fetched_bytes;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ana_hidroweb::fetch_public_text;
    use chrono::Utc;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn path(ext: &str) -> PathBuf {
        let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "ana-contract-{}-{}.{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap(),
            ext
        ))
    }

    fn archive(entries: &[(&str, &[u8])]) -> PathBuf {
        let path = path("zip");
        let file = File::create(&path).unwrap();
        let mut zip = ZipWriter::new(file);
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn imports_only_core_daily_fields_and_checks_definitions_in_requested_scope() {
        let db_path = path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        db::clear_staging(&connection).unwrap();
        let archive = archive(&[
            (
                "74100000_Cotas.csv",
                include_bytes!("../../tests/fixtures/ana-74100000-cotas.csv"),
            ),
            (
                "74100000_Clima.csv",
                include_bytes!("../../tests/fixtures/ana-737039-clima.csv"),
            ),
        ]);
        let filter = HashSet::from(["level".to_owned()]);
        let size = fs::metadata(&archive).unwrap().len();
        let parsed = parse_archive(
            &mut connection,
            &archive,
            size,
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
            Some(&filter),
            false,
        )
        .unwrap();
        assert!(parsed.variables.contains("level"));
        assert!(
            parsed
                .warnings
                .iter()
                .any(|warning| warning.contains("Clima.csv") && warning.contains("not imported"))
        );
        let row: (String, String, String, String, Option<f64>) = connection.query_row(
            "SELECT station_number,variable,observed_at,version,value FROM temp.staged_observation LIMIT 1",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).unwrap();
        assert_eq!(row.0, "ana:74100000");
        assert_eq!(row.1, "level");
        assert_eq!(row.2, "2026-05-01T17:00:00.000000000-03:00");
        assert_eq!(row.3, "provider_raw");

        db::clear_staging(&connection).unwrap();
        let empty_period = parse_archive(
            &mut connection,
            &archive,
            size,
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()),
            NaiveDate::from_ymd_opt(2027, 1, 31).unwrap(),
            Some(&filter),
            false,
        )
        .unwrap();
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM temp.staged_observation", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        assert_eq!(empty_period.checked.len(), 1);
        assert!(
            empty_period
                .streams
                .values()
                .any(|stream| stream.requested_rows == 0)
        );

        db::clear_staging(&connection).unwrap();
        let conflict = parse_archive(
            &mut connection,
            &archive,
            size,
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(1965, 1, 1).unwrap()),
            NaiveDate::from_ymd_opt(1965, 12, 31).unwrap(),
            Some(&filter),
            false,
        )
        .err()
        .unwrap();
        assert!(format!("{conflict:#}").contains("incompatible"));
        let _ = fs::remove_file(archive);
        drop(connection);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn ignored_monthly_and_annual_summary_cells_cannot_reject_daily_imports() {
        let mut fixture = decode_csv(include_bytes!(
            "../../tests/fixtures/ana-74100000-cotas.csv"
        ))
        .unwrap();
        let original = "17:00;0;1;236;110;141;6;25;0;0;0;;0;124";
        assert!(fixture.contains(original));
        fixture = fixture.replace(
            original,
            "17:00;0;1;bad-number;bad-number;bad-number;bad-day;bad-day;bad;bad;bad;bad-number;bad;124",
        );
        let archive = archive(&[("74100000_Cotas.csv", fixture.as_bytes())]);
        let db_path = path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        db::clear_staging(&connection).unwrap();
        let filter = HashSet::from(["level".to_owned()]);
        let parsed = parse_archive(
            &mut connection,
            &archive,
            fs::metadata(&archive).unwrap().len(),
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
            Some(&filter),
            false,
        )
        .unwrap();
        assert!(parsed.variables.contains("level"));
        assert!(
            connection
                .query_row(
                    "SELECT count(*) FROM temp.staged_observation WHERE variable='level'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap()
                > 0
        );
        drop(connection);
        let _ = fs::remove_file(archive);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn latest_coverage_through_the_requested_end_is_a_noop_and_refresh_reopens_explicit_scope() {
        let db_path = path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        let station = Station {
            code: "74100000".to_owned(),
            name: None,
            municipality: None,
            region: None,
            uf: None,
            latitude: None,
            longitude: None,
            elevation_m: None,
            founded_on: None,
        };
        let station_number = db::store_station_for(
            &connection,
            PROVIDER,
            STATION_TYPE,
            "hidroweb-conventional-csv",
            &station,
        )
        .unwrap();
        db::seed_variable(&connection, "level", "cm", "Water level").unwrap();
        db::ensure_station_variable_with_definition(
            &connection,
            &station_number,
            "level",
            "daily",
            "daily_mean",
            "",
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        let start =
            db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2026, 5, 1).unwrap())
                .unwrap();
        let end = db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2026, 5, 2).unwrap())
            .unwrap();
        db::apply_staged_import(
            &mut connection,
            &ImportCounts::default(),
            &[CheckedCoverage {
                station_number,
                variable: "level".to_owned(),
                start,
                end,
            }],
        )
        .unwrap();
        let filter = HashSet::from(["level".to_owned()]);
        assert!(
            !station_has_gaps(
                &connection,
                "74100000",
                StartSpec::Latest,
                NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
                Some(&filter),
                false,
            )
            .unwrap()
        );
        assert!(
            station_has_gaps(
                &connection,
                "74100000",
                StartSpec::Date(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap()),
                NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
                Some(&filter),
                true,
            )
            .unwrap()
        );
        drop(connection);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn rejects_incompatible_interval_before_covered_scope_can_skip_retrieval() {
        let db_path = path("sqlite");
        let connection = db::open(&db_path).unwrap();
        let station = db::store_station_for(
            &connection,
            PROVIDER,
            STATION_TYPE,
            "",
            &Station {
                code: "74100001".to_owned(),
                name: None,
                municipality: None,
                region: None,
                uf: None,
                latitude: None,
                longitude: None,
                elevation_m: None,
                founded_on: None,
            },
        )
        .unwrap();
        db::seed_variable(&connection, "rain", "mm", "Precipitation").unwrap();
        db::ensure_station_variable(&connection, &station, "rain", "hourly", "total").unwrap();
        connection
            .execute(
                "INSERT INTO retrieval_coverage(station_number,variable,start,end,retrieved_at) VALUES(?1,'rain','2026-05-01T00:00:00.000000000-03:00','2026-06-01T00:00:00.000000000-03:00',?2)",
                rusqlite::params![station, db::now_text()],
            )
            .unwrap();
        let selected = HashSet::from(["rain".to_owned()]);

        let error = station_has_gaps(
            &connection,
            "74100001",
            StartSpec::Date(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
            Some(&selected),
            false,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("already registered with interval hourly")
        );
        drop(connection);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn latest_mixed_progress_skips_empty_variable_scopes_with_and_without_refresh() {
        let db_path = path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        db::clear_staging(&connection).unwrap();
        let archive = archive(&[
            (
                "74100000_Cotas.csv",
                include_bytes!("../../tests/fixtures/ana-74100000-cotas.csv"),
            ),
            (
                "74100000_Vazoes.csv",
                include_bytes!("../../tests/fixtures/ana-74100000-vazoes.csv"),
            ),
        ]);
        let filter = HashSet::from(["level".to_owned(), "flow".to_owned()]);
        let _parsed = parse_archive(
            &mut connection,
            &archive,
            fs::metadata(&archive).unwrap().len(),
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(2026, 4, 30).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            Some(&filter),
            false,
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        let station_number = "ana:74100000".to_owned();
        let coverage = [
            ("level", "2026-05-01", "2026-05-02"),
            ("flow", "2026-04-01", "2026-05-01"),
        ]
        .into_iter()
        .map(|(variable, start, end)| CheckedCoverage {
            station_number: station_number.clone(),
            variable: variable.to_owned(),
            start: db::midnight_boundary(
                &connection,
                NaiveDate::parse_from_str(start, "%Y-%m-%d").unwrap(),
            )
            .unwrap(),
            end: db::midnight_boundary(
                &connection,
                NaiveDate::parse_from_str(end, "%Y-%m-%d").unwrap(),
            )
            .unwrap(),
        })
        .collect::<Vec<_>>();
        db::apply_staged_import(&mut connection, &ImportCounts::default(), &coverage).unwrap();

        assert!(
            station_has_gaps(
                &connection,
                "74100000",
                StartSpec::Latest,
                NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
                Some(&filter),
                false,
            )
            .unwrap()
        );
        for refresh in [false, true] {
            db::clear_staging(&connection).unwrap();
            let parsed = parse_archive(
                &mut connection,
                &archive,
                fs::metadata(&archive).unwrap().len(),
                "74100000",
                None,
                StartSpec::Latest,
                NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
                Some(&filter),
                refresh,
            )
            .unwrap();
            assert!(
                parsed
                    .checked
                    .contains_key(&(station_number.clone(), "flow".to_owned()))
            );
            assert!(
                !parsed
                    .checked
                    .contains_key(&(station_number.clone(), "level".to_owned()))
            );
        }
        drop(connection);
        let _ = fs::remove_file(archive);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn latest_validates_every_selected_variable_and_all_station_errors_are_collected() {
        let db_path = path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        let station_number = db::store_station_for(
            &connection,
            PROVIDER,
            STATION_TYPE,
            "hidroweb-conventional-csv",
            &Station {
                code: "74100000".to_owned(),
                name: None,
                municipality: None,
                region: None,
                uf: None,
                latitude: None,
                longitude: None,
                elevation_m: None,
                founded_on: None,
            },
        )
        .unwrap();
        db::seed_variable(&connection, "level", "cm", "Water level").unwrap();
        db::ensure_station_variable_with_definition(
            &connection,
            &station_number,
            "level",
            "daily",
            "daily_mean",
            "fixture",
        )
        .unwrap();
        let start =
            db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2026, 4, 1).unwrap())
                .unwrap();
        let end = db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2026, 5, 1).unwrap())
            .unwrap();
        db::clear_staging(&connection).unwrap();
        db::apply_staged_import(
            &mut connection,
            &ImportCounts::default(),
            &[CheckedCoverage {
                station_number,
                variable: "level".to_owned(),
                start,
                end,
            }],
        )
        .unwrap();
        let filter = HashSet::from(["level".to_owned(), "rain".to_owned()]);
        let error = station_has_gaps(
            &connection,
            "74100000",
            StartSpec::Latest,
            NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            Some(&filter),
            false,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("74100000/rain"));

        let mut failures = Vec::new();
        assert_eq!(
            station_gap_result("74100000", Err(error), true, &mut failures).unwrap(),
            None
        );
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("74100000/rain"));
        assert!(
            station_gap_result(
                "74100000",
                Err(anyhow::anyhow!("missing coverage")),
                false,
                &mut Vec::new(),
            )
            .is_err()
        );
        drop(connection);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn canonical_selection_accepts_supported_variables_and_rejects_unsupported_ones() {
        assert!(parse_variables("rain,ana_climate_p11_h0700_monthly_maximum").is_err());
        assert!(parse_variables("rain_daily").is_err());
        assert_eq!(
            parse_variables("level").unwrap().unwrap(),
            HashSet::from(["level".to_owned()])
        );
        assert_eq!(
            parse_variables("all").unwrap().unwrap(),
            HashSet::from(["rain".to_owned(), "level".to_owned(), "flow".to_owned()])
        );
    }

    #[test]
    fn bounded_public_get_retries_a_truncated_body_without_persisting_attempt_history() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let server = thread::spawn(move || {
            for (declared, body) in [(5, b"ab".as_slice()), (2, b"ok".as_slice())] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut limiter = RequestRateLimiter::default();
        let body = fetch_public_text(
            &client,
            "test-run",
            &mut limiter,
            &format!("http://{address}/"),
            32,
            "test GET",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }
}

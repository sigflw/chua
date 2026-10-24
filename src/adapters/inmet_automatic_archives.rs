use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::adapters::FetchResult;
use crate::db::{
    self, CheckedCoverage, Coverage, ImportCounts, StagedObservation, Station, Variable,
};

pub const VARIABLES: [Variable; 17] = [
    Variable {
        code: "precipitation_total_hourly",
        unit: "mm",
        interval: "hourly",
        statistic: "total",
        description: "Hourly total precipitation",
    },
    Variable {
        code: "station_pressure_hourly",
        unit: "hPa",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly station pressure",
    },
    Variable {
        code: "station_pressure_max_previous_hour",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum station pressure in the previous hour",
    },
    Variable {
        code: "station_pressure_min_previous_hour",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum station pressure in the previous hour",
    },
    Variable {
        code: "global_radiation_hourly",
        unit: "kJ/m2",
        interval: "hourly",
        statistic: "total",
        description: "Hourly global solar radiation",
    },
    Variable {
        code: "air_temperature_hourly",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly dry-bulb air temperature",
    },
    Variable {
        code: "dew_point_temperature_hourly",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly dew-point temperature",
    },
    Variable {
        code: "air_temperature_max_previous_hour",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum air temperature in the previous hour",
    },
    Variable {
        code: "air_temperature_min_previous_hour",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum air temperature in the previous hour",
    },
    Variable {
        code: "dew_point_max_previous_hour",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum dew-point temperature in the previous hour",
    },
    Variable {
        code: "dew_point_min_previous_hour",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum dew-point temperature in the previous hour",
    },
    Variable {
        code: "relative_humidity_max_previous_hour",
        unit: "%",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum relative humidity in the previous hour",
    },
    Variable {
        code: "relative_humidity_min_previous_hour",
        unit: "%",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum relative humidity in the previous hour",
    },
    Variable {
        code: "relative_humidity_hourly",
        unit: "%",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly relative humidity",
    },
    Variable {
        code: "wind_direction_hourly",
        unit: "degree",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly wind direction",
    },
    Variable {
        code: "wind_gust_max_hourly",
        unit: "m/s",
        interval: "hourly",
        statistic: "maximum",
        description: "Maximum wind gust in the hour",
    },
    Variable {
        code: "wind_speed_hourly",
        unit: "m/s",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Hourly wind speed",
    },
];

const MAX_ENTRIES: usize = 50_000;
const MAX_ENTRY_BYTES: u64 = 1_073_741_824;
const MAX_ARCHIVE_DECOMPRESSED_BYTES: u64 = 8 * 1_073_741_824;
const MAX_CSV_RECORD_BYTES: usize = 64 * 1024;
const MAX_HEADER_COLUMNS: usize = 64;
const STAGE_BATCH_ROWS: usize = 1_000;
const MAX_RETRIES: u32 = 3;

#[derive(Clone, Debug)]
pub struct DownloadedArchive {
    pub manifest_id: i64,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedArchive {
    pub counts: ImportCounts,
    pub source_coverage: Vec<Coverage>,
    pub checked_coverage: Vec<CheckedCoverage>,
    pub stream_coverage: Vec<StreamCoverage>,
    pub actual_start: Option<String>,
    pub actual_end: Option<String>,
    pub matched_stations: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct StreamCoverage {
    pub station_code: String,
    pub variable_code: String,
    pub available_through: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct CoverageRange {
    first: Option<String>,
    last: Option<String>,
    rows: u64,
}

pub struct RateLimiter {
    last_start: Option<Instant>,
    minimum_interval: Duration,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self {
            last_start: None,
            minimum_interval: Duration::from_secs(1),
        }
    }
}

impl RateLimiter {
    #[cfg(test)]
    fn with_interval(minimum_interval: Duration) -> Self {
        Self {
            last_start: None,
            minimum_interval,
        }
    }

    fn wait(&mut self) {
        if let Some(last) = self.last_start {
            let elapsed = last.elapsed();
            if elapsed < self.minimum_interval {
                thread::sleep(self.minimum_interval - elapsed);
            }
        }
        self.last_start = Some(Instant::now());
    }
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Mozilla/5.0 (compatible; inmet-observations/0.1)")
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()?)
}

#[allow(clippy::too_many_arguments)]
pub fn download_archive(
    connection: &Connection,
    client: &Client,
    limiter: &mut RateLimiter,
    request_id: &str,
    year: i32,
    requested_start: &str,
    requested_end: &str,
    directory: &Path,
) -> Result<DownloadedArchive> {
    let url = format!("https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip");
    download_archive_from_url(
        connection,
        client,
        limiter,
        request_id,
        year,
        requested_start,
        requested_end,
        directory,
        &url,
    )
}

#[allow(clippy::too_many_arguments)]
fn download_archive_from_url(
    connection: &Connection,
    client: &Client,
    limiter: &mut RateLimiter,
    request_id: &str,
    year: i32,
    requested_start: &str,
    requested_end: &str,
    directory: &Path,
    url: &str,
) -> Result<DownloadedArchive> {
    fs::create_dir_all(directory)
        .with_context(|| format!("creating download directory {}", directory.display()))?;
    let path = directory.join(format!("{year}.zip.part"));
    let path_string = path.to_string_lossy().into_owned();
    let previous = db::resume_info(connection, year, &path_string)?;
    let manifest_id = db::create_manifest(
        connection,
        request_id,
        year,
        requested_start,
        requested_end,
        &path_string,
    )?;

    let mut validators = previous;
    let mut partial_size = if path.is_file() {
        fs::metadata(&path)?.len()
    } else {
        0
    };
    if partial_size > 0 {
        let can_resume = validators.as_ref().is_some_and(|value| {
            value.etag.as_deref().is_some_and(is_strong_etag) || value.last_modified.is_some()
        });
        if !can_resume {
            fs::remove_file(&path)?;
            partial_size = 0;
        } else if validators.as_ref().and_then(|value| value.expected_size) == Some(partial_size) {
            if validate_zip(&path).is_ok() {
                let sha = checksum(&path)?;
                db::update_manifest_response(
                    connection,
                    manifest_id,
                    validators.as_ref().and_then(|value| value.etag.as_deref()),
                    validators
                        .as_ref()
                        .and_then(|value| value.last_modified.as_deref()),
                    Some(partial_size),
                    "downloaded",
                )?;
                db::update_manifest_downloaded(connection, manifest_id, partial_size, &sha)?;
                return Ok(DownloadedArchive {
                    manifest_id,
                    path,
                    size: partial_size,
                    sha256: sha,
                });
            }
            fs::remove_file(&path)?;
            partial_size = 0;
        }
    }

    let mut last_error = None;
    for attempt_number in 1..=(MAX_RETRIES + 1) {
        if partial_size > 0
            && validators
                .as_ref()
                .is_none_or(|value| resume_validator(value).is_none())
        {
            fs::remove_file(&path).ok();
            partial_size = 0;
        }
        limiter.wait();
        let attempt_id = db::begin_attempt(
            connection,
            request_id,
            manifest_id,
            url,
            attempt_number,
            (partial_size > 0).then_some(partial_size),
        )?;
        let mut request = client.get(url);
        if partial_size > 0 {
            let validator = validators
                .as_ref()
                .and_then(resume_validator)
                .expect("resume requires a validator");
            request = request
                .header(header::RANGE, format!("bytes={partial_size}-"))
                .header(header::IF_RANGE, validator);
        }

        let response = match request.send() {
            Ok(response) => response,
            Err(error) => {
                let message = format!("request failed: {error}");
                db::finish_attempt(connection, attempt_id, None, Some(&message), 0)?;
                last_error = Some(message);
                if attempt_number <= MAX_RETRIES {
                    sleep_backoff(attempt_number, None);
                    continue;
                }
                break;
            }
        };
        let status = response.status();
        let response_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let response_modified = response
            .headers()
            .get(header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let retry_after = retry_after(&response);

        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let complete_size = response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_unsatisfied_content_range);
            let validators_unchanged = !response_etag.as_deref().is_some_and(|value| {
                validators
                    .as_ref()
                    .and_then(|old| old.etag.as_deref())
                    .is_some_and(|old| old != value)
            }) && !response_modified.as_deref().is_some_and(|value| {
                validators
                    .as_ref()
                    .and_then(|old| old.last_modified.as_deref())
                    .is_some_and(|old| old != value)
            });
            if complete_size == Some(partial_size)
                && partial_size > 0
                && validators_unchanged
                && validate_zip(&path).is_ok()
            {
                db::finish_attempt(connection, attempt_id, Some(status.as_u16()), None, 0)?;
                validators = Some(db::ResumeInfo {
                    etag: response_etag
                        .or_else(|| validators.as_ref().and_then(|old| old.etag.clone())),
                    last_modified: response_modified.or_else(|| {
                        validators
                            .as_ref()
                            .and_then(|old| old.last_modified.clone())
                    }),
                    expected_size: Some(partial_size),
                });
                db::update_manifest_response(
                    connection,
                    manifest_id,
                    validators.as_ref().and_then(|value| value.etag.as_deref()),
                    validators
                        .as_ref()
                        .and_then(|value| value.last_modified.as_deref()),
                    Some(partial_size),
                    "downloading",
                )?;
                break;
            }
            let message = if !validators_unchanged {
                "archive validator changed before HTTP 416 completion confirmation"
            } else {
                "range not satisfiable and partial archive incomplete"
            };
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(message),
                0,
            )?;
            fs::remove_file(&path).ok();
            partial_size = 0;
            validators = None;
            last_error = Some(message.to_owned());
            if attempt_number <= MAX_RETRIES {
                continue;
            }
            break;
        }

        if is_transient_status(status) {
            let message = format!("transient HTTP status {}", status.as_u16());
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            last_error = Some(message);
            if attempt_number <= MAX_RETRIES {
                sleep_backoff(attempt_number, retry_after);
                continue;
            }
            break;
        }
        if !status.is_success() {
            let message = format!("HTTP status {}", status.as_u16());
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            db::update_manifest_failure(connection, manifest_id, &message)?;
            bail!("downloading INMET {year} archive failed: {message}");
        }

        let range = if status == StatusCode::PARTIAL_CONTENT {
            Some(
                match response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_content_range)
                {
                    Some(range) if range.start == partial_size => range,
                    _ => {
                        let message =
                            "invalid or mismatched Content-Range; restarting archive download";
                        db::finish_attempt(
                            connection,
                            attempt_id,
                            Some(status.as_u16()),
                            Some(message),
                            0,
                        )?;
                        fs::remove_file(&path).ok();
                        partial_size = 0;
                        validators = None;
                        last_error = Some(message.to_owned());
                        if attempt_number <= MAX_RETRIES {
                            continue;
                        }
                        break;
                    }
                },
            )
        } else {
            None
        };
        if status == StatusCode::PARTIAL_CONTENT && partial_size > 0 {
            let old_etag = validators.as_ref().and_then(|value| value.etag.as_deref());
            let old_modified = validators
                .as_ref()
                .and_then(|value| value.last_modified.as_deref());
            if response_etag
                .as_deref()
                .is_some_and(|value| old_etag.is_some_and(|old| old != value))
                || response_modified
                    .as_deref()
                    .is_some_and(|value| old_modified.is_some_and(|old| old != value))
            {
                let message = "archive validator changed during byte resumption; restarting";
                db::finish_attempt(
                    connection,
                    attempt_id,
                    Some(status.as_u16()),
                    Some(message),
                    0,
                )?;
                fs::remove_file(&path).ok();
                partial_size = 0;
                validators = None;
                last_error = Some(message.to_owned());
                if attempt_number <= MAX_RETRIES {
                    continue;
                }
                break;
            }
        }

        let response_len = response.content_length();
        let total_size = range.as_ref().map(|value| value.total).or(response_len);
        if let Some(range) = &range
            && response_len.is_some_and(|length| length != range.end - range.start + 1)
        {
            let message = "Content-Length does not match Content-Range";
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(message),
                0,
            )?;
            fs::remove_file(&path).ok();
            partial_size = 0;
            validators = None;
            last_error = Some(message.to_owned());
            if attempt_number <= MAX_RETRIES {
                continue;
            }
            break;
        }
        db::update_manifest_response(
            connection,
            manifest_id,
            response_etag.as_deref(),
            response_modified.as_deref(),
            total_size,
            "downloading",
        )?;
        validators = Some(db::ResumeInfo {
            etag: response_etag,
            last_modified: response_modified,
            expected_size: total_size,
        });

        let append = status == StatusCode::PARTIAL_CONTENT && partial_size > 0;
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&path)?;
        if append {
            file.seek(SeekFrom::End(0))?;
        }
        let (copied, copy_error) = copy_counted(response, &mut file);
        file.flush()?;
        partial_size = file.metadata()?.len();
        if let Some(error) = copy_error {
            let message = format!("archive body interrupted: {error}");
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                copied,
            )?;
            last_error = Some(message);
            if attempt_number <= MAX_RETRIES {
                sleep_backoff(attempt_number, None);
                continue;
            }
            break;
        }
        if response_len.is_some_and(|expected| expected != copied)
            || range
                .as_ref()
                .is_some_and(|value| value.end - value.start + 1 != copied)
            || total_size.is_some_and(|expected| expected != partial_size)
        {
            let message = format!(
                "incomplete archive body: received {copied} bytes, file has {partial_size}"
            );
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                copied,
            )?;
            last_error = Some(message);
            if attempt_number <= MAX_RETRIES {
                sleep_backoff(attempt_number, None);
                continue;
            }
            break;
        }
        db::finish_attempt(connection, attempt_id, Some(status.as_u16()), None, copied)?;
        break;
    }

    if !path.is_file() {
        let message =
            last_error.unwrap_or_else(|| "download failed without a response file".to_owned());
        db::update_manifest_failure(connection, manifest_id, &message)?;
        bail!("downloading INMET {year} archive failed: {message}");
    }
    let size = fs::metadata(&path)?.len();
    if validators
        .as_ref()
        .and_then(|value| value.expected_size)
        .is_some_and(|expected| expected != size)
    {
        let message = format!("downloaded archive size {size} does not match expected size");
        db::update_manifest_failure(connection, manifest_id, &message)?;
        bail!("INMET {year} archive is incomplete: {message}");
    }
    if let Err(error) = validate_zip(&path) {
        let message = format!("archive is not a valid supported ZIP: {error:#}");
        db::update_manifest_failure(connection, manifest_id, &message)?;
        bail!("INMET {year} archive is invalid: {message}");
    }
    let sha = checksum(&path)?;
    db::update_manifest_response(
        connection,
        manifest_id,
        validators.as_ref().and_then(|value| value.etag.as_deref()),
        validators
            .as_ref()
            .and_then(|value| value.last_modified.as_deref()),
        Some(size),
        "downloaded",
    )?;
    db::update_manifest_downloaded(connection, manifest_id, size, &sha)?;
    Ok(DownloadedArchive {
        manifest_id,
        path,
        size,
        sha256: sha,
    })
}

fn copy_counted(mut response: Response, writer: &mut File) -> (u64, Option<io::Error>) {
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        match response.read(&mut buffer) {
            Ok(0) => return (copied, None),
            Ok(read) => {
                if let Err(error) = writer.write_all(&buffer[..read]) {
                    return (copied, Some(error));
                }
                copied += read as u64;
            }
            Err(error) => return (copied, Some(error)),
        }
    }
}

fn is_transient_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

fn is_strong_etag(value: &str) -> bool {
    let value = value.trim();
    !value.starts_with("W/") && value.starts_with('"') && value.ends_with('"')
}

fn resume_validator(value: &db::ResumeInfo) -> Option<&str> {
    value
        .etag
        .as_deref()
        .filter(|etag| is_strong_etag(etag))
        .or(value.last_modified.as_deref())
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value)
        .ok()
        .and_then(|when| when.duration_since(SystemTime::now()).ok())
}

fn sleep_backoff(attempt: u32, retry_after: Option<Duration>) {
    let exponential = Duration::from_secs(1_u64 << (attempt - 1).min(6));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as u64;
    let jitter = Duration::from_millis(nanos % 251);
    thread::sleep(retry_after.unwrap_or(exponential + jitter));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
    total: u64,
}

fn parse_content_range(value: &str) -> Option<ByteRange> {
    let (unit, range) = value.split_once(' ')?;
    if unit != "bytes" {
        return None;
    }
    let (bounds, total) = range.split_once('/')?;
    let (start, end) = bounds.split_once('-')?;
    let result = ByteRange {
        start: start.parse().ok()?,
        end: end.parse().ok()?,
        total: total.parse().ok()?,
    };
    (result.start <= result.end && result.end < result.total).then_some(result)
}

fn parse_unsatisfied_content_range(value: &str) -> Option<u64> {
    let (unit, range) = value.split_once(' ')?;
    if unit != "bytes" {
        return None;
    }
    let (unsatisfied, total) = range.split_once('/')?;
    (unsatisfied == "*").then(|| total.parse().ok()).flatten()
}

pub fn validate_zip(path: &Path) -> Result<()> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut archive = ZipArchive::new(file).context("reading ZIP directory")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "ZIP has too many entries ({})",
        archive.len()
    );
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        ensure!(
            entry.size() <= MAX_ENTRY_BYTES,
            "ZIP entry {} exceeds the 1 GiB limit",
            entry.name()
        );
    }
    Ok(())
}

fn checksum(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn scan_archive_stations(path: &Path, connection: &Connection) -> Result<Vec<String>> {
    validate_zip(path)?;
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut stations = Vec::new();
    let mut archive_decompressed = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name().to_owned();
        if !is_station_csv(&name) {
            continue;
        }
        let station = read_station_metadata(entry, &mut archive_decompressed)
            .with_context(|| format!("reading station metadata in {name}"))?;
        db::store_station(connection, &station)?;
        stations.push(station.code);
    }
    stations.sort();
    stations.dedup();
    ensure!(
        !stations.is_empty(),
        "INMET archive contains no supported station CSV files"
    );
    Ok(stations)
}

fn read_station_metadata<R: Read>(reader: R, archive_bytes: &mut u64) -> Result<Station> {
    let bounded_reader = BoundedCsvReader::new(reader, archive_bytes);
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .has_headers(false)
        .flexible(true)
        .from_reader(bounded_reader);
    let mut record = csv::ByteRecord::new();
    let mut station = Station {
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
    while csv.read_byte_record(&mut record)? {
        let Some(key) = record.get(0) else {
            continue;
        };
        let normalized = normalize_header(key);
        if normalized == "DATA" || normalized.starts_with("DATAYYYYMMDD") {
            break;
        }
        let value = record
            .get(1)
            .map(decode_text)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if normalized.contains("CODIGO") || normalized.contains("WMO") {
            station.code = value;
        } else if normalized.starts_with("ESTAC") {
            station.name = nonempty(value);
        } else if normalized.starts_with("REGIAO") {
            station.region = nonempty(value);
        } else if normalized == "UF" {
            station.uf = nonempty(value);
        } else if normalized.starts_with("LATITUDE") {
            station.latitude = parse_metadata_number(&value);
        } else if normalized.starts_with("LONGITUDE") {
            station.longitude = parse_metadata_number(&value);
        } else if normalized.starts_with("ALTITUDE") {
            station.elevation_m = parse_metadata_number(&value);
        } else if normalized.starts_with("DATADEFUNDACAO") {
            station.founded_on = nonempty(value);
        }
    }
    ensure!(
        !station.code.is_empty(),
        "station metadata has no CODIGO (WMO) field"
    );
    Ok(station)
}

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

#[allow(clippy::too_many_arguments)]
pub fn parse_archive(
    connection: &mut Connection,
    archive: &DownloadedArchive,
    request_id: &str,
    selected_stations: Option<&HashSet<String>>,
    selected_variables: &[usize],
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
) -> Result<ParsedArchive> {
    db::clear_staging(connection)?;
    db::mark_manifest_importing(connection, archive.manifest_id)?;
    let file = File::open(&archive.path)?;
    let mut zip = ZipArchive::new(file).context("opening downloaded INMET ZIP")?;
    ensure!(
        zip.len() <= MAX_ENTRIES,
        "ZIP has too many entries ({})",
        zip.len()
    );
    let selected_set = selected_stations;
    let mut parsed = ParsedArchive::default();
    let mut source_coverage = HashMap::<i64, CoverageRange>::new();
    let mut checked_coverage = HashMap::<i64, (NaiveDate, String)>::new();
    let mut stream_coverage = HashMap::<i64, StreamCoverage>::new();
    let mut actual_min: Option<String> = None;
    let mut actual_max: Option<String> = None;
    let mut archive_decompressed = 0_u64;
    let mut supported_station_csvs = 0_usize;

    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let name = entry.name().to_owned();
        if !is_station_csv(&name) {
            continue;
        }
        supported_station_csvs += 1;
        ensure!(
            entry.size() <= MAX_ENTRY_BYTES,
            "ZIP entry {name} exceeds the 1 GiB declared-size limit"
        );
        if let Some(selected) = selected_set
            && !station_filename_matches(&name, selected)
        {
            continue;
        }
        let summary = parse_station_csv(
            connection,
            entry,
            &name,
            request_id,
            selected_set,
            selected_variables,
            default_start,
            starts,
            end,
            &mut source_coverage,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut archive_decompressed,
        )
        .with_context(|| format!("parsing INMET file {name}"))?;
        if let Some(min) = summary.actual_min
            && actual_min.as_ref().is_none_or(|current| min < *current)
        {
            actual_min = Some(min);
        }
        if let Some(max) = summary.actual_max
            && actual_max.as_ref().is_none_or(|current| max > *current)
        {
            actual_max = Some(max);
        }
        parsed.counts.parsed_rows += summary.rows;
        parsed.matched_stations.insert(summary.station_code);
    }
    ensure!(
        supported_station_csvs > 0,
        "INMET archive contains no supported station CSV files"
    );

    parsed.counts.fetched_bytes = archive.size;
    parsed.source_coverage = source_coverage
        .into_iter()
        .filter_map(|(series_id, range)| {
            Some(Coverage {
                series_id,
                first_at: range.first?,
                last_at: range.last?,
                rows: range.rows,
            })
        })
        .collect();
    parsed.source_coverage.sort_by_key(|value| value.series_id);
    parsed.checked_coverage = checked_coverage
        .into_iter()
        .filter_map(|(series_id, (start, through))| {
            (!through.is_empty()).then_some(CheckedCoverage {
                series_id,
                requested_start: start.format("%Y-%m-%d").to_string(),
                checked_through: through,
            })
        })
        .collect();
    parsed.checked_coverage.sort_by_key(|value| value.series_id);
    parsed.stream_coverage = stream_coverage.into_values().collect();
    parsed.stream_coverage.sort_by(|left, right| {
        left.station_code
            .cmp(&right.station_code)
            .then(left.variable_code.cmp(&right.variable_code))
    });
    parsed.actual_start = actual_min;
    parsed.actual_end = actual_max;
    Ok(parsed)
}

#[derive(Debug, Default)]
struct EntrySummary {
    station_code: String,
    rows: u64,
    actual_min: Option<String>,
    actual_max: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn parse_station_csv<R: Read>(
    connection: &mut Connection,
    reader: R,
    name: &str,
    request_id: &str,
    selected_stations: Option<&HashSet<String>>,
    selected_variables: &[usize],
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
    source_coverage: &mut HashMap<i64, CoverageRange>,
    checked_coverage: &mut HashMap<i64, (NaiveDate, String)>,
    stream_coverage: &mut HashMap<i64, StreamCoverage>,
    archive_decompressed: &mut u64,
) -> Result<EntrySummary> {
    let bounded_reader = BoundedCsvReader::new(reader, archive_decompressed);
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .has_headers(false)
        .flexible(true)
        .from_reader(bounded_reader);
    let mut record = csv::ByteRecord::new();
    let mut station = Station {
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
        if normalized.contains("CODIGO") || normalized.contains("WMO") {
            station.code = value;
        } else if normalized.starts_with("ESTAC") {
            station.name = nonempty(value);
        } else if normalized.starts_with("REGIAO") {
            station.region = nonempty(value);
        } else if normalized == "UF" {
            station.uf = nonempty(value);
        } else if normalized.starts_with("LATITUDE") {
            station.latitude = parse_metadata_number(&value);
        } else if normalized.starts_with("LONGITUDE") {
            station.longitude = parse_metadata_number(&value);
        } else if normalized.starts_with("ALTITUDE") {
            station.elevation_m = parse_metadata_number(&value);
        } else if normalized.starts_with("DATADEFUNDACAO") {
            station.founded_on = nonempty(value);
        }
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

    let station_id = db::store_station(connection, &station)?;
    let mut series_ids = HashMap::new();
    for variable_index in selected_variables {
        let variable = VARIABLES
            .get(*variable_index)
            .context("invalid variable index")?;
        let series_id = db::ensure_series(connection, station_id, variable)?;
        series_ids.insert(*variable_index, series_id);
    }

    let import_time = db::now_text();
    let mut staged = Vec::with_capacity(STAGE_BATCH_ROWS * selected_variables.len());
    let mut summary = EntrySummary {
        station_code: station.code.clone(),
        ..EntrySummary::default()
    };
    for variable_index in selected_variables {
        let variable = &VARIABLES[*variable_index];
        let series_id = series_ids[variable_index];
        let start = starts
            .get(&(station.code.clone(), variable.code.to_owned()))
            .copied()
            .or(default_start)
            .context("missing resolved start for station series")?;
        checked_coverage
            .entry(series_id)
            .or_insert((start, String::new()));
        stream_coverage.entry(series_id).or_insert(StreamCoverage {
            station_code: station.code.clone(),
            variable_code: variable.code.to_owned(),
            available_through: None,
        });
    }
    while csv.read_byte_record(&mut record)? {
        if record.iter().all(|field| field.is_empty()) {
            continue;
        }
        ensure!(
            record.len() >= required_field_count,
            "row {} has {} fields; expected at least {required_field_count} in {name}",
            summary.rows + 1,
            record.len()
        );
        for (column, value) in record.iter().enumerate().take(header_fields.len()) {
            ensure!(
                !header_fields[column].is_empty() || value.is_empty(),
                "row {} has unexpected nonempty data in blank header column {} in {name}",
                summary.rows + 1,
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
                summary.rows + 1
            );
        }
        if record.get(0).is_none_or(|value| value.is_empty()) {
            bail!("row {} has no observation date in {name}", summary.rows + 1);
        }
        let (date, observed_at, source_time) =
            parse_source_date(record.get(0).unwrap(), record.get(1).unwrap())?;
        summary.rows += 1;
        if summary
            .actual_min
            .as_ref()
            .is_none_or(|current| observed_at < *current)
        {
            summary.actual_min = Some(observed_at.clone());
        }
        if summary
            .actual_max
            .as_ref()
            .is_none_or(|current| observed_at > *current)
        {
            summary.actual_max = Some(observed_at.clone());
        }
        for variable_index in selected_variables {
            let variable = &VARIABLES[*variable_index];
            let series_id = series_ids[variable_index];
            let coverage = source_coverage.entry(series_id).or_default();
            if coverage
                .first
                .as_ref()
                .is_none_or(|current| observed_at < *current)
            {
                coverage.first = Some(observed_at.clone());
            }
            if coverage
                .last
                .as_ref()
                .is_none_or(|current| observed_at > *current)
            {
                coverage.last = Some(observed_at.clone());
            }
            coverage.rows += 1;
            let start = starts
                .get(&(station.code.clone(), variable.code.to_owned()))
                .copied()
                .or(default_start)
                .context("missing resolved start for station series")?;
            if date < start || date > end {
                continue;
            }
            let stream = stream_coverage
                .get_mut(&series_id)
                .expect("stream coverage initialized for each selected series");
            if stream
                .available_through
                .as_ref()
                .is_none_or(|current| observed_at > *current)
            {
                stream.available_through = Some(observed_at.clone());
            }
            let slot = checked_coverage.get_mut(&series_id).unwrap();
            if observed_at > slot.1 {
                slot.1 = observed_at.clone();
            }
            if slot.0 > start {
                slot.0 = start;
            }
            let stream = stream_coverage.get_mut(&series_id).unwrap();
            if stream
                .available_through
                .as_ref()
                .is_none_or(|current| observed_at > *current)
            {
                stream.available_through = Some(observed_at.clone());
            }
            if let Some((column, _, source_unit)) = header_map
                .iter()
                .find(|(_, index, _)| index == variable_index)
            {
                ensure!(
                    record.len() > *column,
                    "row {} has fewer columns than header in {name}",
                    summary.rows
                );
                let (value, source_value) = parse_value(record.get(*column).unwrap())
                    .with_context(|| {
                        format!(
                            "row {} column {} ({})",
                            summary.rows,
                            column + 1,
                            variable.code
                        )
                    })?;
                staged.push(StagedObservation {
                    series_id,
                    observed_at: observed_at.clone(),
                    source_record_key: String::new(),
                    source_time: source_time.clone(),
                    time_basis: "UTC".to_owned(),
                    value,
                    source_value,
                    source_unit: (*source_unit).to_owned(),
                    quality_flags: "[]".to_owned(),
                    request_id: request_id.to_owned(),
                    imported_at: import_time.clone(),
                });
            }
        }
        if summary.rows.is_multiple_of(STAGE_BATCH_ROWS as u64) {
            db::stage_batch(connection, &staged)?;
            staged.clear();
        }
    }
    db::stage_batch(connection, &staged)?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::{
        net::{Shutdown, TcpListener, TcpStream},
        sync::mpsc,
    };

    struct MockResponse {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        content_length: usize,
    }

    struct MockServer {
        url: String,
        receiver: mpsc::Receiver<(Instant, String)>,
        handle: thread::JoinHandle<()>,
    }

    impl MockServer {
        fn finish(self) -> Vec<(Instant, String)> {
            let requests = self.receiver.into_iter().collect();
            self.handle.join().unwrap();
            requests
        }
    }

    fn mock_response(
        status: u16,
        reason: &'static str,
        body: &[u8],
        content_length: usize,
        headers: &[(&str, &str)],
    ) -> MockResponse {
        MockResponse {
            status,
            reason,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: body.to_vec(),
            content_length,
        }
    }

    fn start_mock_server(responses: Vec<MockResponse>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let started = Instant::now();
                let request = read_request(&mut stream);
                sender.send((started, request)).unwrap();
                let mut headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status, response.reason, response.content_length
                );
                for (name, value) in response.headers {
                    headers.push_str(&format!("{name}: {value}\r\n"));
                }
                headers.push_str("\r\n");
                stream.write_all(headers.as_bytes()).unwrap();
                stream.write_all(&response.body).unwrap();
                stream.shutdown(Shutdown::Both).ok();
            }
        });
        MockServer {
            url: format!("http://{address}/archive.zip"),
            receiver,
            handle,
        }
    }

    fn read_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            let read = stream.read(&mut buffer).unwrap();
            assert_ne!(read, 0, "client closed before sending headers");
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                return String::from_utf8_lossy(&request).into_owned();
            }
            assert!(
                request.len() < 16 * 1024,
                "request headers exceeded test cap"
            );
        }
    }

    fn test_zip() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(cursor);
        zip.start_file("payload.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"archive payload").unwrap();
        zip.finish().unwrap().into_inner()
    }

    fn test_run_directory(prefix: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("runs")
            .join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn test_run_file(prefix: &str, suffix: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&directory).unwrap();
        directory.join(format!(
            "{prefix}-{}-{}.{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            suffix
        ))
    }

    fn test_db() -> (PathBuf, Connection, String, PathBuf) {
        let directory = test_run_directory("inmet-download");
        let path = directory.join("test.sqlite");
        let connection = db::open(&path).unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            "inmet",
            "automatic",
            "[\"A001\"]",
            "[\"all\"]",
            "historical",
            "2025-01-01",
            "2025-01-02",
        )
        .unwrap();
        let downloads = directory.join("downloads");
        (directory, connection, request_id, downloads)
    }

    fn seed_partial(
        connection: &Connection,
        request_id: &str,
        directory: &Path,
        bytes: &[u8],
        etag: &str,
        expected_size: u64,
    ) -> PathBuf {
        std::fs::create_dir_all(directory).unwrap();
        let path = directory.join("2025.zip.part");
        std::fs::write(&path, bytes).unwrap();
        let manifest = db::create_manifest(
            connection,
            request_id,
            2025,
            "2025-01-01",
            "2025-01-02",
            path.to_str().unwrap(),
        )
        .unwrap();
        db::update_manifest_response(
            connection,
            manifest,
            Some(etag),
            None,
            Some(expected_size),
            "failed",
        )
        .unwrap();
        path
    }

    fn cleanup_test_db(connection: Connection, directory: &Path) {
        drop(connection);
        std::fs::remove_dir_all(directory).ok();
    }

    fn mock_client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    fn download_mock(
        connection: &Connection,
        request_id: &str,
        downloads: &Path,
        url: &str,
        limiter: &mut RateLimiter,
    ) -> Result<DownloadedArchive> {
        download_archive_from_url(
            connection,
            &mock_client(),
            limiter,
            request_id,
            2025,
            "2025-01-01",
            "2025-01-02",
            downloads,
            url,
        )
    }

    fn manifest_status(connection: &Connection, request_id: &str) -> String {
        connection
            .query_row(
                "SELECT status FROM manifest WHERE request_id=?1 ORDER BY manifest_id DESC LIMIT 1",
                [request_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn attempts(
        connection: &Connection,
        request_id: &str,
    ) -> Vec<(Option<i64>, Option<String>, i64)> {
        let mut statement = connection
            .prepare("SELECT status_code,error,response_bytes FROM http_attempt WHERE request_id=?1 ORDER BY attempt_id")
            .unwrap();
        statement
            .query_map([request_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    #[test]
    fn interrupted_body_resumes_with_matching_strong_validator_and_rate_spacing() {
        let bytes = test_zip();
        let split = bytes.len() / 2;
        let suffix = &bytes[split..];
        let server = start_mock_server(vec![
            mock_response(
                200,
                "OK",
                &bytes[..split],
                bytes.len(),
                &[("ETag", "\"v1\"")],
            ),
            mock_response(
                206,
                "Partial Content",
                suffix,
                suffix.len(),
                &[
                    (
                        "Content-Range",
                        &format!("bytes {split}-{}/{}", bytes.len() - 1, bytes.len()),
                    ),
                    ("ETag", "\"v1\""),
                ],
            ),
        ]);
        let (directory, connection, request_id, downloads) = test_db();
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::default(),
        )
        .unwrap();
        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].1.contains(&format!("range: bytes={split}-")));
        assert!(requests[1].1.contains("if-range: \"v1\""));
        assert!(requests[1].0.duration_since(requests[0].0) >= Duration::from_secs(1));
        assert_eq!(std::fs::read(&result.path).unwrap(), bytes);
        assert_eq!(manifest_status(&connection, &request_id), "downloaded");
        let attempt_rows = attempts(&connection, &request_id);
        assert_eq!(attempt_rows.len(), 2);
        assert!(
            attempt_rows[0]
                .1
                .as_deref()
                .unwrap()
                .contains("interrupted")
        );
        assert_eq!(attempt_rows[1].0, Some(206));
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn ignored_range_restarts_from_zero_instead_of_appending() {
        let bytes = test_zip();
        let (directory, connection, request_id, downloads) = test_db();
        let part = &bytes[..bytes.len() / 2];
        seed_partial(
            &connection,
            &request_id,
            &downloads,
            part,
            "\"v1\"",
            bytes.len() as u64,
        );
        let server = start_mock_server(vec![mock_response(
            200,
            "OK",
            &bytes,
            bytes.len(),
            &[("ETag", "\"v1\"")],
        )]);
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap();
        let requests = server.finish();
        assert!(requests[0].1.contains("range: bytes="));
        assert_eq!(std::fs::read(&result.path).unwrap(), bytes);
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn weak_etag_is_never_sent_as_if_range() {
        let bytes = test_zip();
        let (directory, connection, request_id, downloads) = test_db();
        seed_partial(
            &connection,
            &request_id,
            &downloads,
            &bytes[..bytes.len() / 2],
            "W/\"v1\"",
            bytes.len() as u64,
        );
        let server = start_mock_server(vec![mock_response(
            200,
            "OK",
            &bytes,
            bytes.len(),
            &[("ETag", "W/\"v1\"")],
        )]);
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap();
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].1.contains("range: bytes="));
        assert!(!requests[0].1.contains("if-range:"));
        assert_eq!(std::fs::read(result.path).unwrap(), bytes);
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn changed_validator_during_206_discards_partial_and_restarts() {
        let bytes = test_zip();
        let (directory, connection, request_id, downloads) = test_db();
        let part = &bytes[..bytes.len() / 2];
        seed_partial(
            &connection,
            &request_id,
            &downloads,
            part,
            "\"v1\"",
            bytes.len() as u64,
        );
        let server = start_mock_server(vec![
            mock_response(
                206,
                "Partial Content",
                &bytes[part.len()..],
                bytes.len() - part.len(),
                &[
                    (
                        "Content-Range",
                        &format!("bytes {}-{}/{}", part.len(), bytes.len() - 1, bytes.len()),
                    ),
                    ("ETag", "\"v2\""),
                ],
            ),
            mock_response(200, "OK", &bytes, bytes.len(), &[("ETag", "\"v2\"")]),
        ]);
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap();
        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].1.contains("range: bytes="));
        assert!(!requests[1].1.contains("range: bytes="));
        assert!(
            attempts(&connection, &request_id)[0]
                .1
                .as_deref()
                .unwrap()
                .contains("validator changed")
        );
        assert_eq!(std::fs::read(&result.path).unwrap(), bytes);
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn http_416_accepts_complete_partial_only_when_validator_is_unchanged() {
        let bytes = test_zip();
        let (directory, connection, request_id, downloads) = test_db();
        seed_partial(
            &connection,
            &request_id,
            &downloads,
            &bytes,
            "\"v1\"",
            bytes.len() as u64 + 1,
        );
        let server = start_mock_server(vec![mock_response(
            416,
            "Range Not Satisfiable",
            b"",
            0,
            &[
                ("Content-Range", &format!("bytes */{}", bytes.len())),
                ("ETag", "\"v1\""),
            ],
        )]);
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap();
        assert_eq!(server.finish().len(), 1);
        assert_eq!(std::fs::read(&result.path).unwrap(), bytes);
        assert_eq!(manifest_status(&connection, &request_id), "downloaded");
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn changed_validator_on_416_restarts_and_incomplete_416_restarts() {
        for (partial, response_etag) in
            [(test_zip(), "\"v2\""), (test_zip()[..8].to_vec(), "\"v1\"")]
        {
            let bytes = test_zip();
            let (directory, connection, request_id, downloads) = test_db();
            seed_partial(
                &connection,
                &request_id,
                &downloads,
                &partial,
                "\"v1\"",
                bytes.len() as u64 + 1,
            );
            let server = start_mock_server(vec![
                mock_response(
                    416,
                    "Range Not Satisfiable",
                    b"",
                    0,
                    &[
                        ("Content-Range", &format!("bytes */{}", bytes.len())),
                        ("ETag", response_etag),
                    ],
                ),
                mock_response(200, "OK", &bytes, bytes.len(), &[("ETag", "\"v2\"")]),
            ]);
            let result = download_mock(
                &connection,
                &request_id,
                &downloads,
                &server.url,
                &mut RateLimiter::with_interval(Duration::ZERO),
            )
            .unwrap();
            let requests = server.finish();
            assert_eq!(requests.len(), 2);
            assert!(!requests[1].1.contains("range: bytes="));
            assert_eq!(std::fs::read(&result.path).unwrap(), bytes);
            cleanup_test_db(connection, &directory);
        }
    }

    #[test]
    fn honors_retry_after_and_stops_after_four_total_attempts() {
        let bytes = test_zip();
        let server = start_mock_server(vec![
            mock_response(429, "Too Many Requests", b"", 0, &[("Retry-After", "2")]),
            mock_response(200, "OK", &bytes, bytes.len(), &[]),
        ]);
        let (directory, connection, request_id, downloads) = test_db();
        let result = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap();
        let requests = server.finish();
        assert!(requests[1].0.duration_since(requests[0].0) >= Duration::from_secs(2));
        assert_eq!(attempts(&connection, &request_id).len(), 2);
        std::fs::remove_file(result.path).unwrap();
        cleanup_test_db(connection, &directory);

        let (directory, connection, request_id, downloads) = test_db();
        let server = start_mock_server(
            (0..4)
                .map(|_| mock_response(503, "Service Unavailable", b"", 0, &[("Retry-After", "0")]))
                .collect(),
        );
        let error = download_mock(
            &connection,
            &request_id,
            &downloads,
            &server.url,
            &mut RateLimiter::with_interval(Duration::ZERO),
        )
        .unwrap_err();
        assert!(error.to_string().contains("archive failed"));
        assert_eq!(server.finish().len(), 4);
        db::finish_request(
            &connection,
            &request_id,
            "failed",
            None,
            Some(&error.to_string()),
        )
        .unwrap();
        assert_eq!(attempts(&connection, &request_id).len(), 4);
        assert!(
            attempts(&connection, &request_id)
                .iter()
                .all(|attempt| attempt.0 == Some(503) && attempt.1.is_some())
        );
        assert_eq!(manifest_status(&connection, &request_id), "failed");
        let status: String = connection
            .query_row(
                "SELECT status FROM request WHERE request_id=?1",
                [&request_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "failed");
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn rejects_corrupt_and_truncated_zip_with_persisted_failures() {
        let valid_zip = test_zip();
        for bad_body in [b"not a ZIP".as_slice(), &valid_zip[..valid_zip.len() / 2]] {
            let (directory, connection, request_id, downloads) = test_db();
            let server = start_mock_server(vec![mock_response(
                200,
                "OK",
                bad_body,
                bad_body.len(),
                &[],
            )]);
            let error = download_mock(
                &connection,
                &request_id,
                &downloads,
                &server.url,
                &mut RateLimiter::with_interval(Duration::ZERO),
            )
            .unwrap_err();
            assert!(error.to_string().contains("invalid"));
            assert_eq!(server.finish().len(), 1);
            assert_eq!(manifest_status(&connection, &request_id), "failed");
            assert_eq!(attempts(&connection, &request_id)[0].0, Some(200));
            db::finish_request(
                &connection,
                &request_id,
                "failed",
                None,
                Some(&error.to_string()),
            )
            .unwrap();
            let request_status: String = connection
                .query_row(
                    "SELECT status FROM request WHERE request_id=?1",
                    [&request_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(request_status, "failed");
            cleanup_test_db(connection, &directory);
        }
    }

    #[test]
    fn bounded_reader_rejects_oversized_record_and_aggregate_input() {
        let mut total = 0_u64;
        let reader = BoundedCsvReader::with_limits(
            std::io::Cursor::new(b"123456789\n"),
            &mut total,
            100,
            100,
            4,
        );
        let mut csv = csv::ReaderBuilder::new()
            .has_headers(false)
            .from_reader(reader);
        let mut record = csv::ByteRecord::new();
        assert!(csv.read_byte_record(&mut record).is_err());

        let mut total = 0_u64;
        let mut reader =
            BoundedCsvReader::with_limits(std::io::Cursor::new(b"12345"), &mut total, 4, 100, 100);
        let mut bytes = Vec::new();
        assert!(reader.read_to_end(&mut bytes).is_err());

        let mut total = 0_u64;
        let mut reader =
            BoundedCsvReader::with_limits(std::io::Cursor::new(b"12345"), &mut total, 100, 4, 100);
        let mut bytes = Vec::new();
        assert!(reader.read_to_end(&mut bytes).is_err());
    }

    struct OneByteReader<R>(R);

    impl<R: Read> Read for OneByteReader<R> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            self.0.read(&mut buffer[..1])
        }
    }

    #[test]
    fn bounded_reader_keeps_escaped_quote_state_across_one_byte_reads() {
        let quoted_field = b"\"a\"\"\n123456789012345\"\r\n";
        let mut total = 0_u64;
        let reader = BoundedCsvReader::with_limits(
            OneByteReader(std::io::Cursor::new(quoted_field)),
            &mut total,
            1_024,
            1_024,
            16,
        );
        let mut csv = csv::ReaderBuilder::new()
            .has_headers(false)
            .from_reader(reader);
        let mut record = csv::ByteRecord::new();
        assert!(csv.read_byte_record(&mut record).is_err());
    }

    #[test]
    fn rejects_archive_without_supported_station_csv_and_persists_failure() {
        let (directory, mut connection, request_id, _) = test_db();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let archive_path = directory.join("empty-source.zip");
        let bytes = test_zip();
        std::fs::write(&archive_path, &bytes).unwrap();
        let manifest = db::create_manifest(
            &connection,
            &request_id,
            2025,
            "2025-01-01",
            "2025-01-02",
            archive_path.to_str().unwrap(),
        )
        .unwrap();
        let scan_error = scan_archive_stations(&archive_path, &connection).unwrap_err();
        assert!(scan_error.to_string().contains("no supported station CSV"));
        db::update_manifest_failure(&connection, manifest, &scan_error.to_string()).unwrap();
        assert_eq!(manifest_status(&connection, &request_id), "failed");
        let archive = DownloadedArchive {
            manifest_id: manifest,
            path: archive_path,
            size: bytes.len() as u64,
            sha256: "fixture".to_owned(),
        };
        let error = parse_archive(
            &mut connection,
            &archive,
            &request_id,
            None,
            &(0..VARIABLES.len()).collect::<Vec<_>>(),
            Some(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()),
            &HashMap::new(),
            NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("no supported station CSV"));
        db::update_manifest_parse_failure(
            &connection,
            manifest,
            &ImportCounts::default(),
            &error.to_string(),
        )
        .unwrap();
        db::finish_request(
            &connection,
            &request_id,
            "failed",
            None,
            Some(&error.to_string()),
        )
        .unwrap();
        assert_eq!(manifest_status(&connection, &request_id), "failed");
        let status: String = connection
            .query_row(
                "SELECT status FROM request WHERE request_id=?1",
                [&request_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "failed");
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn publication_lag_does_not_advance_a_stream_checkpoint() {
        let directory = test_run_directory("inmet-lag");
        let mut connection = db::open(&directory.join("lag.sqlite")).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            "inmet",
            "automatic",
            "[\"A001\"]",
            "[\"all\"]",
            "historical",
            "2025-01-02",
            "2025-01-02",
        )
        .unwrap();
        let selected = HashSet::from(["A001".to_owned()]);
        let starts = VARIABLES
            .iter()
            .map(|variable| {
                (
                    ("A001".to_owned(), variable.code.to_owned()),
                    NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
                )
            })
            .collect::<HashMap<_, _>>();
        db::clear_staging(&connection).unwrap();
        let mut source_coverage = HashMap::new();
        let mut checked_coverage = HashMap::new();
        let mut stream_coverage = HashMap::new();
        let mut decompressed = 0_u64;
        let end = NaiveDate::from_ymd_opt(2025, 1, 2).unwrap();
        let summary = parse_station_csv(
            &mut connection,
            &include_bytes!("../../tests/fixtures/inmet-2025-a001.csv")[..],
            "INMET_CO_DF_A001_BRASILIA.CSV",
            &request_id,
            Some(&selected),
            &(0..VARIABLES.len()).collect::<Vec<_>>(),
            None,
            &starts,
            end,
            &mut source_coverage,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut decompressed,
        )
        .unwrap();
        assert_eq!(summary.rows, 2);
        assert!(
            stream_coverage
                .values()
                .all(|coverage| coverage.available_through.is_none())
        );
        assert!(
            checked_coverage
                .values()
                .all(|(_, through)| through.is_empty())
        );
        let stream_warnings = publication_warnings(
            &selected,
            &VARIABLES
                .iter()
                .map(|variable| variable.code.to_owned())
                .collect::<Vec<_>>(),
            &stream_coverage
                .values()
                .map(|coverage| {
                    (
                        (
                            coverage.station_code.clone(),
                            coverage.variable_code.clone(),
                        ),
                        coverage.available_through.clone(),
                    )
                })
                .collect(),
            end,
        );
        assert!(stream_warnings[0].contains("no checkpoint advanced"));

        let manifest = db::create_manifest(
            &connection,
            &request_id,
            2025,
            "2025-01-02",
            "2025-01-02",
            "fixture.zip",
        )
        .unwrap();
        let source = source_coverage
            .into_iter()
            .map(|(series_id, range)| Coverage {
                series_id,
                first_at: range.first.unwrap(),
                last_at: range.last.unwrap(),
                rows: range.rows,
            })
            .collect::<Vec<_>>();
        db::apply_staged_import(
            &mut connection,
            &request_id,
            manifest,
            &ImportCounts::default(),
            &source,
            &[],
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            db::latest_for_series(&connection, "A001", VARIABLES[0].code).unwrap(),
            None
        );
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn rejects_nonempty_extra_source_fields() {
        let directory = test_run_directory("inmet-extra");
        let mut connection = db::open(&directory.join("extra.sqlite")).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            "inmet",
            "automatic",
            "A001",
            "all",
            "historical",
            "2025-01-01",
            "2025-01-01",
        )
        .unwrap();
        let selected = HashSet::from(["A001".to_owned()]);
        let starts = VARIABLES
            .iter()
            .map(|variable| {
                (
                    ("A001".to_owned(), variable.code.to_owned()),
                    NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut malformed = include_bytes!("../../tests/fixtures/inmet-2025-a001.csv").to_vec();
        let row = malformed
            .windows(b"2025/01/01;0000 UTC".len())
            .position(|window| window == b"2025/01/01;0000 UTC")
            .unwrap();
        let newline = malformed[row..]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap()
            + row;
        let insert_at = if newline > 0 && malformed[newline - 1] == b'\r' {
            newline - 1
        } else {
            newline
        };
        malformed.splice(insert_at..insert_at, b";UNEXPECTED".iter().copied());
        let mut source_coverage = HashMap::new();
        let mut checked_coverage = HashMap::new();
        let mut stream_coverage = HashMap::new();
        let mut decompressed = 0_u64;
        let error = parse_station_csv(
            &mut connection,
            &malformed[..],
            "INMET_CO_DF_A001_BRASILIA.CSV",
            &request_id,
            Some(&selected),
            &(0..VARIABLES.len()).collect::<Vec<_>>(),
            None,
            &starts,
            NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
            &mut source_coverage,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut decompressed,
        )
        .unwrap_err();
        assert!(error.to_string().contains("unexpected nonempty fields"));

        let mut malformed = include_bytes!("../../tests/fixtures/inmet-2025-a001.csv").to_vec();
        let row = malformed
            .windows(b"2025/01/01;0000 UTC".len())
            .position(|window| window == b"2025/01/01;0000 UTC")
            .unwrap();
        let newline = malformed[row..]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap()
            + row;
        let insert_at = if newline > 0 && malformed[newline - 1] == b'\r' {
            newline - 1
        } else {
            newline
        };
        malformed.splice(insert_at..insert_at, b"UNEXPECTED".iter().copied());
        let error = parse_station_csv(
            &mut connection,
            &malformed[..],
            "INMET_CO_DF_A001_BRASILIA.CSV",
            &request_id,
            Some(&selected),
            &(0..VARIABLES.len()).collect::<Vec<_>>(),
            None,
            &starts,
            NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
            &mut source_coverage,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut decompressed,
        )
        .unwrap_err();
        assert!(error.to_string().contains("blank header column"));
        cleanup_test_db(connection, &directory);
    }

    #[test]
    fn maps_all_seventeen_legacy_columns_and_rejects_unknowns() {
        let headers: [&[u8]; 17] = [
            b"PRECIPITA\xC7\xC3O TOTAL, HOR\xC1RIO (mm)",
            b"PRESSAO ATMOSFERICA AO NIVEL DA ESTACAO, HORARIA (mB)",
            b"PRESS\xC3O ATMOSFERICA MAX.NA HORA ANT. (AUT) (mB)",
            b"PRESS\xC3O ATMOSFERICA MIN. NA HORA ANT. (AUT) (mB)",
            b"RADIACAO GLOBAL (KJ/m\xB2)",
            b"TEMPERATURA DO AR - BULBO SECO, HORARIA (\xB0C)",
            b"TEMPERATURA DO PONTO DE ORVALHO (\xB0C)",
            b"TEMPERATURA M\xC1XIMA NA HORA ANT. (AUT) (\xB0C)",
            b"TEMPERATURA M\xCDNIMA NA HORA ANT. (AUT) (\xB0C)",
            b"TEMPERATURA ORVALHO MAX. NA HORA ANT. (AUT) (\xB0C)",
            b"TEMPERATURA ORVALHO MIN. NA HORA ANT. (AUT) (\xB0C)",
            b"UMIDADE REL. MAX. NA HORA ANT. (AUT) (%)",
            b"UMIDADE REL. MIN. NA HORA ANT. (AUT) (%)",
            b"UMIDADE RELATIVA DO AR, HORARIA (%)",
            b"VENTO, DIRE\xC7\xC3O HORARIA (gr) (\xB0 (gr))",
            b"VENTO, RAJADA MAXIMA (m/s)",
            b"VENTO, VELOCIDADE HORARIA (m/s)",
        ];
        for (expected, header) in headers.iter().enumerate() {
            assert_eq!(
                map_variable_header(header),
                Some(expected),
                "{}",
                normalize_header(header)
            );
        }
        assert_eq!(map_variable_header(b"NOVA VARIAVEL (unit)"), None);
        assert_eq!(source_unit_for(1, headers[1]), "mB");
        assert_eq!(
            source_unit_for(1, b"PRESSAO AO NIVEL DA ESTACAO (hPa)"),
            "hPa"
        );
        assert!(validate_utc_hour_header(b"HORA (UTC)").is_ok());
        assert!(validate_utc_hour_header(b"HORA LOCAL").is_err());
    }

    #[test]
    fn parses_decimal_comma_zero_and_missing_marker() {
        assert_eq!(parse_value(b"0,4").unwrap(), (Some(0.4), "0,4".to_owned()));
        assert_eq!(parse_value(b"0").unwrap(), (Some(0.0), "0".to_owned()));
        assert_eq!(parse_value(b"-9999").unwrap(), (None, "-9999".to_owned()));
        assert_eq!(parse_value(b"").unwrap(), (None, "".to_owned()));
    }

    #[test]
    fn validates_content_range_before_resuming() {
        assert_eq!(
            parse_content_range("bytes 1024-2047/4096"),
            Some(ByteRange {
                start: 1024,
                end: 2047,
                total: 4096
            })
        );
        assert_eq!(parse_content_range("bytes 0-4/4"), None);
        assert_eq!(parse_content_range("bytes 8-4/9"), None);
        assert_eq!(parse_unsatisfied_content_range("bytes */2048"), Some(2048));
    }

    #[test]
    fn imports_verified_2025_header_and_utc_timestamp_fixture() {
        let path = test_run_file("inmet-fixture", "sqlite");
        let mut connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            "inmet",
            "automatic",
            "[\"A001\"]",
            "[\"all\"]",
            "historical",
            "2025-01-01",
            "2025-01-01",
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        let selected = HashSet::from(["A001".to_owned()]);
        let starts = VARIABLES
            .iter()
            .map(|variable| {
                (
                    ("A001".to_owned(), variable.code.to_owned()),
                    NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut source_coverage = HashMap::new();
        let mut checked_coverage = HashMap::new();
        let mut stream_coverage = HashMap::new();
        let mut decompressed = 0_u64;
        let summary = parse_station_csv(
            &mut connection,
            &include_bytes!("../../tests/fixtures/inmet-2025-a001.csv")[..],
            "INMET_CO_DF_A001_BRASILIA.CSV",
            &request_id,
            Some(&selected),
            &(0..VARIABLES.len()).collect::<Vec<_>>(),
            None,
            &starts,
            NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
            &mut source_coverage,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut decompressed,
        )
        .unwrap();
        assert_eq!(summary.rows, 2);
        assert_eq!(source_coverage.len(), VARIABLES.len());
        assert_eq!(checked_coverage.len(), VARIABLES.len());
        assert_eq!(stream_coverage.len(), VARIABLES.len());
        assert!(
            stream_coverage
                .values()
                .all(|coverage| coverage.available_through.as_deref()
                    == Some("2025-01-01T01:00:00Z"))
        );
        let staged: i64 = connection
            .query_row("SELECT count(*) FROM temp.staged_observation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(staged, 34);
        let precipitation: f64 = connection.query_row(
            "SELECT value FROM temp.staged_observation s JOIN observed_series r ON r.series_id=s.series_id
             WHERE r.variable_code='precipitation_total_hourly' AND s.observed_at='2025-01-01T00:00:00Z'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(precipitation, 0.0);
        let pressure_source_unit: String = connection.query_row(
            "SELECT source_unit FROM temp.staged_observation s JOIN observed_series r ON r.series_id=s.series_id
             WHERE r.variable_code='station_pressure_hourly' LIMIT 1",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(pressure_source_unit, "mB");
        let lag_warnings = publication_warnings(
            &selected,
            &VARIABLES
                .iter()
                .map(|variable| variable.code.to_owned())
                .collect::<Vec<_>>(),
            &stream_coverage
                .values()
                .map(|coverage| {
                    (
                        (
                            coverage.station_code.clone(),
                            coverage.variable_code.clone(),
                        ),
                        coverage.available_through.clone(),
                    )
                })
                .collect(),
            NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
        );
        assert_eq!(lag_warnings.len(), 1);
        assert!(lag_warnings[0].contains("publication may lag"));
        drop(connection);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
    }
}

#[derive(Clone, Copy)]
enum StartSpec {
    Latest,
    Date(NaiveDate),
}

#[allow(clippy::too_many_arguments)]
pub fn run_fetch(
    connection: &mut Connection,
    request_id: &str,
    stations_arg: &str,
    mode_arg: &str,
    start_arg: &str,
    end_arg: &str,
    variables_arg: &str,
    download_dir: &Path,
) -> Result<FetchResult> {
    let mode = mode_arg.to_ascii_lowercase();
    ensure!(
        mode == "historical" || mode == "incremental",
        "--mode must be historical or incremental"
    );
    let selected_stations = parse_stations(stations_arg)?;
    let selected_variables = parse_variables(variables_arg)?;
    db::seed_variables(connection, &VARIABLES)?;

    let today = Utc::now().date_naive();
    let start_spec = parse_start(start_arg)?;
    let end = resolve_end(end_arg, today)?;
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current UTC date {today}"
    );

    let mut limiter = RateLimiter::default();
    let http = client()?;
    let downloads_dir = download_dir.to_path_buf();
    let mut preloaded = None;
    let mut station_codes = selected_stations
        .as_ref()
        .map(|values| values.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    if matches!(start_spec, StartSpec::Latest) && selected_stations.is_none() {
        let year = today.year();
        let catalog = download_archive(
            connection,
            &http,
            &mut limiter,
            request_id,
            year,
            &format!("{year}-01-01"),
            &today.format("%Y-%m-%d").to_string(),
            &downloads_dir,
        )?;
        if let Err(error) = scan_archive_stations(&catalog.path, connection) {
            db::update_manifest_failure(connection, catalog.manifest_id, &format!("{error:#}"))?;
            return Err(error)
                .context("building station list from the current INMET annual archive");
        }
        station_codes.extend(db::known_station_codes(connection)?);
        station_codes.sort();
        station_codes.dedup();
        ensure!(
            !station_codes.is_empty(),
            "INMET current archive and local database contain no automatic stations"
        );
        preloaded = Some(catalog);
    }

    let (default_start, starts) = match start_spec {
        StartSpec::Date(value) => (Some(value), HashMap::new()),
        StartSpec::Latest => (
            None,
            resolve_latest_starts(connection, &station_codes, &selected_variables)?,
        ),
    };

    let mut resolved_starts = serde_json::Map::new();
    if let Some(start) = default_start {
        for variable_index in &selected_variables {
            resolved_starts.insert(
                format!(
                    "{}:{}",
                    if selected_stations.is_none() {
                        "all"
                    } else {
                        "selected"
                    },
                    VARIABLES[*variable_index].code
                ),
                serde_json::Value::String(start.format("%Y-%m-%d").to_string()),
            );
        }
    } else {
        for ((station, variable), start) in &starts {
            resolved_starts.insert(
                format!("{station}:{variable}"),
                serde_json::Value::String(start.format("%Y-%m-%d").to_string()),
            );
        }
    }

    let minimum_start = validate_resolved_starts(default_start, &starts, end)?;

    let mut warnings = incremental_warnings(
        &mode,
        default_start,
        selected_stations.as_ref(),
        &station_codes,
        &starts,
        end,
    );
    let starts_json = serde_json::Value::Object(resolved_starts).to_string();
    db::update_resolution(
        connection,
        request_id,
        &starts_json,
        &end.format("%Y-%m-%d").to_string(),
        &serde_json::to_string(&warnings)?,
    )?;

    let years = (minimum_start.year()..=end.year()).collect::<Vec<_>>();
    let selected_variable_names = selected_variables
        .iter()
        .map(|index| VARIABLES[*index].code.to_owned())
        .collect::<Vec<_>>();
    let mut counts = db::ImportCounts::default();
    let mut seen_stations = HashSet::new();
    let mut available_coverage = HashMap::<(String, String), Option<String>>::new();
    for year in &years {
        let requested_start = minimum_start.format("%Y-%m-%d").to_string();
        let requested_end = end.format("%Y-%m-%d").to_string();
        let archive = if preloaded.as_ref().is_some_and(|value| {
            let name = value
                .path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            name == format!("{year}.zip.part")
        }) {
            preloaded.take().unwrap()
        } else {
            download_archive(
                connection,
                &http,
                &mut limiter,
                request_id,
                *year,
                &requested_start,
                &requested_end,
                &downloads_dir,
            )?
        };
        let parsed = match parse_archive(
            connection,
            &archive,
            request_id,
            selected_stations.as_ref(),
            &selected_variables,
            default_start,
            &starts,
            end,
        ) {
            Ok(parsed) => parsed,
            Err(error) => {
                db::update_manifest_parse_failure(
                    connection,
                    archive.manifest_id,
                    &db::ImportCounts::default(),
                    &format!("{error:#}"),
                )?;
                return Err(error);
            }
        };
        let mut year_counts = parsed.counts.clone();
        let applied = match db::apply_staged_import(
            connection,
            request_id,
            archive.manifest_id,
            &year_counts,
            &parsed.source_coverage,
            &parsed.checked_coverage,
            parsed.actual_start.as_deref(),
            parsed.actual_end.as_deref(),
        ) {
            Ok(counts) => counts,
            Err(error) => {
                db::update_manifest_parse_failure(
                    connection,
                    archive.manifest_id,
                    &year_counts,
                    &format!("{error:#}"),
                )?;
                return Err(error)
                    .context("committing imported observations and synchronization state");
            }
        };
        year_counts.inserted = applied.inserted;
        year_counts.updated = applied.updated;
        year_counts.missing = applied.missing;
        add_counts(&mut counts, &year_counts);
        seen_stations.extend(parsed.matched_stations.iter().cloned());
        for coverage in parsed.stream_coverage {
            let key = (coverage.station_code, coverage.variable_code);
            let current = available_coverage.entry(key).or_insert(None);
            if coverage
                .available_through
                .as_ref()
                .is_some_and(|available| current.as_ref().is_none_or(|old| available > old))
            {
                *current = coverage.available_through;
            }
        }
        println!(
            "year={year} sha256={} source_coverage={}..{} source_rows={} inserted={} updated={} missing={}",
            archive.sha256,
            parsed.actual_start.as_deref().unwrap_or("none"),
            parsed.actual_end.as_deref().unwrap_or("none"),
            parsed.counts.parsed_rows,
            applied.inserted,
            applied.updated,
            applied.missing
        );
        fs::remove_file(&archive.path).with_context(|| {
            format!(
                "removing successfully imported temporary archive {}",
                archive.path.display()
            )
        })?;
    }

    if let Some(selected) = &selected_stations {
        let missing = selected
            .difference(&seen_stations)
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            bail!(
                "no station CSV was found for {} requested station(s) in the selected years: {}",
                missing.len(),
                missing.join(", ")
            );
        }
    }

    let coverage_stations = selected_stations
        .as_ref()
        .cloned()
        .unwrap_or_else(|| seen_stations.clone());
    warnings.extend(publication_warnings(
        &coverage_stations,
        &selected_variable_names,
        &available_coverage,
        end,
    ));
    db::update_resolution(
        connection,
        request_id,
        &starts_json,
        &end.format("%Y-%m-%d").to_string(),
        &serde_json::to_string(&warnings)?,
    )?;

    Ok(FetchResult {
        end: end.format("%Y-%m-%d").to_string(),
        years,
        artifacts: Vec::new(),
        stations: seen_stations.len(),
        variables: selected_variable_names,
        counts,
        warnings,
        failures: Vec::new(),
    })
}

fn resolve_end(value: &str, today_utc: NaiveDate) -> Result<NaiveDate> {
    let end = if value.eq_ignore_ascii_case("now") {
        today_utc
    } else {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .with_context(|| format!("invalid --end date {value:?}; use YYYY-MM-DD or now"))?
    };
    ensure!(
        end <= today_utc,
        "--end resolves to {end}, after the current UTC date {today_utc}"
    );
    Ok(end)
}

fn resolve_latest_starts(
    connection: &Connection,
    station_codes: &[String],
    selected_variables: &[usize],
) -> Result<HashMap<(String, String), NaiveDate>> {
    let mut starts = HashMap::new();
    let mut missing = Vec::new();
    for station_code in station_codes {
        for variable_index in selected_variables {
            let variable = &VARIABLES[*variable_index];
            match db::latest_for_series(connection, station_code, variable.code)? {
                Some(value) => {
                    let date = NaiveDate::parse_from_str(&value, "%Y-%m-%d")
                        .with_context(|| format!("invalid synchronization boundary {value:?}"))?;
                    starts.insert((station_code.clone(), variable.code.to_owned()), date);
                }
                None => missing.push(format!("{station_code}/{}", variable.code)),
            }
        }
    }
    if !missing.is_empty() {
        let examples = missing
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "--start latest has no successful local synchronization state for {} selected station series ({}); provide an explicit start date",
            missing.len(),
            examples
        );
    }
    Ok(starts)
}

fn validate_resolved_starts(
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
) -> Result<NaiveDate> {
    let minimum_start = default_start
        .or_else(|| starts.values().copied().min())
        .context("no stations or synchronization boundaries were resolved")?;
    ensure!(
        minimum_start.year() >= 2000,
        "INMET automatic annual archives are available from 2000; resolved start was {minimum_start}"
    );
    ensure!(
        minimum_start <= end,
        "resolved start {minimum_start} is after end {end}"
    );
    for start in starts.values() {
        ensure!(
            *start <= end,
            "a resolved latest boundary {start} is after end {end}"
        );
        ensure!(
            start.year() >= 2000,
            "INMET automatic annual archives are available from 2000; resolved start was {start}"
        );
    }
    Ok(minimum_start)
}

pub(crate) fn publication_warnings(
    stations: &HashSet<String>,
    variables: &[String],
    available: &HashMap<(String, String), Option<String>>,
    requested_end: NaiveDate,
) -> Vec<String> {
    let mut unavailable = Vec::new();
    let mut lagging = Vec::new();
    for station in stations {
        for variable in variables {
            match available
                .get(&(station.clone(), variable.clone()))
                .and_then(Option::as_deref)
            {
                None => unavailable.push(format!("{station}/{variable}")),
                Some(timestamp) => {
                    let date = NaiveDate::parse_from_str(&timestamp[..10], "%Y-%m-%d");
                    if date.is_ok_and(|date| date < requested_end) {
                        lagging.push(format!("{station}/{variable} through {timestamp}"));
                    }
                }
            }
        }
    }
    let mut warnings = Vec::new();
    if !unavailable.is_empty() {
        let examples = unavailable
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "no source observations were found in the requested date range for {} selected station series; no checkpoint advanced for them. Examples: {examples}",
            unavailable.len()
        ));
    }
    if !lagging.is_empty() {
        let examples = lagging
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "INMET source coverage ends before requested end {requested_end} for {} selected station series; checkpoints stop at the latest verified source timestamps. publication may lag. Examples: {examples}",
            lagging.len()
        ));
    }
    warnings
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

fn parse_stations(value: &str) -> Result<Option<HashSet<String>>> {
    if value.trim().eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let stations = value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    ensure!(
        !stations.is_empty(),
        "--stations must contain a station code or all"
    );
    ensure!(!stations.contains("ALL"), "use --stations all by itself");
    for station in &stations {
        ensure!(
            station.bytes().all(|byte| byte.is_ascii_alphanumeric()),
            "invalid station code {station:?}; use letters and digits without losing leading zeros"
        );
    }
    Ok(Some(stations))
}

fn parse_variables(value: &str) -> Result<Vec<usize>> {
    if value.trim().eq_ignore_ascii_case("all") {
        return Ok((0..VARIABLES.len()).collect());
    }
    let requested = value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    ensure!(
        !requested.is_empty(),
        "--variables must contain a variable code or all"
    );
    ensure!(
        !requested
            .iter()
            .any(|value| value.eq_ignore_ascii_case("all")),
        "use --variables all by itself"
    );
    let mut selected = Vec::new();
    for name in requested {
        let index = VARIABLES.iter().position(|variable| variable.code.eq_ignore_ascii_case(name))
            .with_context(|| format!("unknown INMET automatic variable {name:?}; use --variables all or a documented code"))?;
        if !selected.contains(&index) {
            selected.push(index);
        }
    }
    Ok(selected)
}

fn incremental_warnings(
    mode: &str,
    default_start: Option<NaiveDate>,
    selected_stations: Option<&HashSet<String>>,
    station_codes: &[String],
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
) -> Vec<String> {
    if mode != "incremental" {
        return Vec::new();
    }
    if let Some(start) = default_start {
        let days = end.signed_duration_since(start).num_days();
        if days > 60 {
            let scope = if selected_stations.is_none() {
                "all automatic stations".to_owned()
            } else {
                format!("{} selected station(s)", station_codes.len())
            };
            return vec![format!(
                "incremental interval {start} through {end} spans {days} elapsed days (>60) for {scope}; continuing"
            )];
        }
        return Vec::new();
    }
    let mut affected = Vec::new();
    for ((station, variable), start) in starts {
        let days = end.signed_duration_since(*start).num_days();
        if days > 60 {
            affected.push((station.clone(), variable.clone(), *start, days));
        }
    }
    if affected.is_empty() {
        return Vec::new();
    }
    affected.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let examples = affected
        .iter()
        .take(8)
        .map(|(station, variable, start, days)| {
            format!("{station}/{variable} from {start} ({days} days)")
        })
        .collect::<Vec<_>>()
        .join("; ");
    vec![format!(
        "incremental interval exceeds 60 days for {} station series; continuing. Affected examples: {examples}",
        affected.len()
    )]
}

#[cfg(test)]
mod orchestration_tests {
    use super::*;

    #[test]
    fn incremental_warning_is_strictly_more_than_sixty_days() {
        let end = NaiveDate::from_ymd_opt(2026, 3, 2).unwrap();
        let sixty = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let sixty_one = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        assert!(
            incremental_warnings("incremental", Some(sixty), None, &[], &HashMap::new(), end)
                .is_empty()
        );
        assert_eq!(
            incremental_warnings(
                "incremental",
                Some(sixty_one),
                None,
                &[],
                &HashMap::new(),
                end
            )
            .len(),
            1
        );
        assert!(
            incremental_warnings(
                "historical",
                Some(sixty_one),
                None,
                &[],
                &HashMap::new(),
                end
            )
            .is_empty()
        );
    }

    #[test]
    fn now_is_resolved_against_the_supplied_single_run_date() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 22).unwrap();
        assert_eq!(resolve_end("now", today).unwrap(), today);
        assert!(resolve_end("2026-10-23", today).is_err());
    }

    #[test]
    fn latest_state_is_required_and_isolated_per_station_series() {
        let runs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        let path = runs.join(format!(
            "inmet-latest-{}-{}.sqlite",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            "inmet",
            "automatic",
            "all",
            "all",
            "historical",
            "2025-01-01",
            "2025-01-02",
        )
        .unwrap();
        let station = |code: &str| {
            db::store_station(
                &connection,
                &db::Station {
                    code: code.to_owned(),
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
            .unwrap()
        };
        let a001 = db::ensure_series(&connection, station("A001"), &VARIABLES[0]).unwrap();
        db::ensure_series(&connection, station("A002"), &VARIABLES[0]).unwrap();
        connection
            .execute(
                "INSERT INTO sync_state(series_id,last_successful_start,last_successful_end,request_id)
                 VALUES (?1,'2025-01-01','2025-01-02',?2)",
                rusqlite::params![a001, request_id],
            )
            .unwrap();
        let selected_variable = [0];
        let a001_start =
            resolve_latest_starts(&connection, &["A001".to_owned()], &selected_variable).unwrap();
        assert_eq!(
            a001_start.get(&("A001".to_owned(), VARIABLES[0].code.to_owned())),
            Some(&NaiveDate::from_ymd_opt(2025, 1, 2).unwrap())
        );
        let error = resolve_latest_starts(
            &connection,
            &["A001".to_owned(), "A002".to_owned()],
            &selected_variable,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("A002/precipitation_total_hourly")
        );
        drop(connection);
        std::fs::remove_file(&path).ok();
        std::fs::remove_file(path.with_extension("sqlite-wal")).ok();
        std::fs::remove_file(path.with_extension("sqlite-shm")).ok();
    }

    #[test]
    fn validates_every_resolved_stream_and_reports_publication_lag_separately() {
        let end = NaiveDate::from_ymd_opt(2025, 2, 2).unwrap();
        let starts = HashMap::from([
            (
                ("A001".to_owned(), "v".to_owned()),
                NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
            ),
            (
                ("A002".to_owned(), "v".to_owned()),
                NaiveDate::from_ymd_opt(2025, 2, 3).unwrap(),
            ),
        ]);
        assert!(
            validate_resolved_starts(None, &starts, end)
                .unwrap_err()
                .to_string()
                .contains("2025-02-03 is after end")
        );

        let stations = HashSet::from(["A001".to_owned(), "A002".to_owned()]);
        let coverage = HashMap::from([
            (
                ("A001".to_owned(), "v".to_owned()),
                Some("2025-02-01T23:00:00Z".to_owned()),
            ),
            (("A002".to_owned(), "v".to_owned()), None),
        ]);
        let warnings = publication_warnings(&stations, &["v".to_owned()], &coverage, end);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("no source observations"));
        assert!(warnings[1].contains("publication may lag"));
    }

    #[test]
    fn accepts_station_codes_with_leading_zeroes_and_rejects_unknown_variables() {
        assert_eq!(
            parse_stations("A001, 0007").unwrap().unwrap(),
            HashSet::from(["A001".to_owned(), "0007".to_owned()])
        );
        assert!(parse_stations("all,A001").is_err());
        assert!(parse_variables("precipitation_total_hourly").is_ok());
        assert!(parse_variables("rain").is_err());
    }
}

fn add_counts(total: &mut ImportCounts, next: &ImportCounts) {
    total.parsed_rows += next.parsed_rows;
    total.inserted += next.inserted;
    total.updated += next.updated;
    total.missing += next.missing;
    total.rejected += next.rejected;
    total.fetched_bytes += next.fetched_bytes;
}

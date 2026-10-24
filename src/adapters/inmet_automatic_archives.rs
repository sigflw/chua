use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::adapters::FetchResult;
use crate::db::{self, CheckedCoverage, ImportCounts, StagedObservation, Station, Variable};

pub const VARIABLES: [Variable; 17] = [
    Variable {
        code: "rain",
        unit: "mm",
        interval: "hourly",
        statistic: "total",
        description: "Precipitation",
    },
    Variable {
        code: "station_pressure",
        unit: "hPa",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Station pressure",
    },
    Variable {
        code: "station_pressure_max",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum station pressure",
    },
    Variable {
        code: "station_pressure_min",
        unit: "hPa",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum station pressure",
    },
    Variable {
        code: "global_radiation",
        unit: "kJ/m2",
        interval: "hourly",
        statistic: "total",
        description: "Global solar radiation",
    },
    Variable {
        code: "air_temperature",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Dry-bulb air temperature",
    },
    Variable {
        code: "dew_point_temperature",
        unit: "°C",
        interval: "hourly",
        statistic: "hourly_reading",
        description: "Dew-point temperature",
    },
    Variable {
        code: "air_temperature_max",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum air temperature",
    },
    Variable {
        code: "air_temperature_min",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum air temperature",
    },
    Variable {
        code: "dew_point_max",
        unit: "°C",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum dew-point temperature",
    },
    Variable {
        code: "dew_point_min",
        unit: "°C",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum dew-point temperature",
    },
    Variable {
        code: "relative_humidity_max",
        unit: "%",
        interval: "previous_hour",
        statistic: "maximum",
        description: "Maximum relative humidity",
    },
    Variable {
        code: "relative_humidity_min",
        unit: "%",
        interval: "previous_hour",
        statistic: "minimum",
        description: "Minimum relative humidity",
    },
    Variable {
        code: "relative_humidity",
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

const MAX_ENTRIES: usize = 50_000;
const MAX_ENTRY_BYTES: u64 = 1_073_741_824;
const MAX_ARCHIVE_DECOMPRESSED_BYTES: u64 = 8 * 1_073_741_824;
const MAX_CSV_RECORD_BYTES: usize = 64 * 1024;
const MAX_HEADER_COLUMNS: usize = 64;
const STAGE_BATCH_ROWS: usize = 1_000;
const MAX_RETRIES: u32 = 3;

#[derive(Clone, Debug)]
pub struct DownloadedArchive {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedArchive {
    pub counts: ImportCounts,
    pub checked_coverage: Vec<CheckedCoverage>,
    pub stream_coverage: Vec<StreamCoverage>,
    pub matched_stations: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct StreamCoverage {
    pub station_code: String,
    pub variable_code: String,
    pub available_through: Option<String>,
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

pub fn download_archive(
    client: &Client,
    limiter: &mut RateLimiter,
    request_id: &str,
    year: i32,
    directory: &Path,
) -> Result<DownloadedArchive> {
    let url = format!("https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip");
    download_archive_from_url(client, limiter, request_id, year, directory, &url)
}

fn download_archive_from_url(
    client: &Client,
    limiter: &mut RateLimiter,
    request_id: &str,
    year: i32,
    directory: &Path,
    url: &str,
) -> Result<DownloadedArchive> {
    fs::create_dir_all(directory)
        .with_context(|| format!("creating download directory {}", directory.display()))?;
    let path = directory.join(format!("{year}.zip.part"));
    let previous = db::read_resume_info(&path)?;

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
                return Ok(DownloadedArchive {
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
        eprintln!(
            "request={request_id} year={year} INMET archive attempt={attempt_number} resumed_bytes={partial_size}"
        );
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
                db::write_resume_info(&path, validators.as_ref().unwrap())?;
                break;
            }
            let message = if !validators_unchanged {
                "archive validator changed before HTTP 416 completion confirmation"
            } else {
                "range not satisfiable and partial archive incomplete"
            };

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

            last_error = Some(message);
            if attempt_number <= MAX_RETRIES {
                sleep_backoff(attempt_number, retry_after);
                continue;
            }
            break;
        }
        if !status.is_success() {
            let message = format!("HTTP status {}", status.as_u16());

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

            fs::remove_file(&path).ok();
            partial_size = 0;
            validators = None;
            last_error = Some(message.to_owned());
            if attempt_number <= MAX_RETRIES {
                continue;
            }
            break;
        }
        validators = Some(db::ResumeInfo {
            etag: response_etag,
            last_modified: response_modified,
            expected_size: total_size,
        });
        db::write_resume_info(&path, validators.as_ref().unwrap())?;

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

            last_error = Some(message);
            if attempt_number <= MAX_RETRIES {
                sleep_backoff(attempt_number, None);
                continue;
            }
            break;
        }

        break;
    }

    if !path.is_file() {
        let message =
            last_error.unwrap_or_else(|| "download failed without a response file".to_owned());

        bail!("downloading INMET {year} archive failed: {message}");
    }
    let size = fs::metadata(&path)?.len();
    if validators
        .as_ref()
        .and_then(|value| value.expected_size)
        .is_some_and(|expected| expected != size)
    {
        let message = format!("downloaded archive size {size} does not match expected size");

        bail!("INMET {year} archive is incomplete: {message}");
    }
    if let Err(error) = validate_zip(&path) {
        let message = format!("archive is not a valid supported ZIP: {error:#}");

        bail!("INMET {year} archive is invalid: {message}");
    }
    let sha = checksum(&path)?;
    Ok(DownloadedArchive {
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
    selected_stations: Option<&HashSet<String>>,
    selected_variables: &[usize],
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
    year: i32,
    refresh: bool,
) -> Result<ParsedArchive> {
    db::clear_staging(connection)?;

    let file = File::open(&archive.path)?;
    let mut zip = ZipArchive::new(file).context("opening downloaded INMET ZIP")?;
    ensure!(
        zip.len() <= MAX_ENTRIES,
        "ZIP has too many entries ({})",
        zip.len()
    );
    let selected_set = selected_stations;
    let mut parsed = ParsedArchive::default();
    let mut checked_coverage = HashMap::<(String, String), Vec<(String, String)>>::new();
    let mut stream_coverage = HashMap::<(String, String), StreamCoverage>::new();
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
            selected_set,
            selected_variables,
            default_start,
            starts,
            end,
            year,
            refresh,
            &mut checked_coverage,
            &mut stream_coverage,
            &mut archive_decompressed,
        )
        .with_context(|| format!("parsing INMET file {name}"))?;
        parsed.counts.parsed_rows += summary.rows;
        parsed.matched_stations.insert(summary.station_code);
    }
    ensure!(
        supported_station_csvs > 0,
        "INMET archive contains no supported station CSV files"
    );

    parsed.counts.fetched_bytes = archive.size;
    parsed.checked_coverage = checked_coverage
        .into_iter()
        .flat_map(|((station_number, variable), ranges)| {
            ranges.into_iter().map(move |(start, end)| CheckedCoverage {
                station_number: station_number.clone(),
                variable: variable.clone(),
                start,
                end,
            })
        })
        .collect();
    parsed.stream_coverage = stream_coverage.into_values().collect();
    parsed.stream_coverage.sort_by(|left, right| {
        left.station_code
            .cmp(&right.station_code)
            .then(left.variable_code.cmp(&right.variable_code))
    });
    Ok(parsed)
}

#[derive(Debug, Default)]
struct EntrySummary {
    station_code: String,
    rows: u64,
}

#[allow(clippy::too_many_arguments)]
fn parse_station_csv<R: Read>(
    connection: &mut Connection,
    reader: R,
    name: &str,
    selected_stations: Option<&HashSet<String>>,
    selected_variables: &[usize],
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
    year: i32,
    refresh: bool,
    checked_coverage: &mut HashMap<(String, String), Vec<(String, String)>>,
    stream_coverage: &mut HashMap<(String, String), StreamCoverage>,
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

    let station_number = db::store_station(connection, &station)?;
    let mut series_ids = HashMap::new();
    for variable_index in selected_variables {
        let variable = VARIABLES
            .get(*variable_index)
            .context("invalid variable index")?;
        db::ensure_station_variable(
            connection,
            &station_number,
            variable.code,
            variable.interval,
            variable.statistic,
        )?;
        series_ids.insert(
            *variable_index,
            (station_number.clone(), variable.code.to_owned()),
        );
    }

    let mut staged = Vec::with_capacity(STAGE_BATCH_ROWS * selected_variables.len());
    let mut gaps_by_variable = HashMap::<usize, Vec<(String, String)>>::new();
    let mut summary = EntrySummary {
        station_code: station.code.clone(),
        ..EntrySummary::default()
    };
    for variable_index in selected_variables {
        let variable = &VARIABLES[*variable_index];
        let pair = series_ids[variable_index].clone();
        let start = starts
            .get(&(station.code.clone(), variable.code.to_owned()))
            .copied()
            .or(default_start)
            .context("missing resolved start for station series")?;
        let requested_start = db::midnight_boundary(connection, start)?;
        let requested_end = db::midnight_boundary(
            connection,
            end.succ_opt().context("end date cannot be advanced")?,
        )?;
        let year_start =
            db::normalize_observed_at(connection, &format!("{year}-01-01T00:00:00Z"), None)?;
        let next_year = year
            .checked_add(1)
            .context("source year cannot be advanced")?;
        let year_end =
            db::normalize_observed_at(connection, &format!("{next_year}-01-01T00:00:00Z"), None)?;
        let scope_start = requested_start.max(year_start);
        let scope_end = requested_end.min(year_end);
        let gaps = if scope_start < scope_end {
            db::uncovered_periods(
                connection,
                &station_number,
                variable.code,
                &scope_start,
                &scope_end,
                refresh,
            )?
        } else {
            Vec::new()
        };
        checked_coverage
            .entry(pair.clone())
            .or_default()
            .extend(gaps.iter().cloned());
        gaps_by_variable.insert(*variable_index, gaps);
        stream_coverage.entry(pair).or_insert(StreamCoverage {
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
        let (_date, source_timestamp, _source_time) =
            parse_source_date(record.get(0).unwrap(), record.get(1).unwrap())?;
        summary.rows += 1;
        for variable_index in selected_variables {
            let variable = &VARIABLES[*variable_index];
            let pair = series_ids[variable_index].clone();
            let observed_at =
                db::normalize_observed_at(connection, &source_timestamp, Some("+00:00"))?;
            if !gaps_by_variable[variable_index].iter().any(|(start, end)| {
                start.as_str() <= observed_at.as_str() && observed_at.as_str() < end.as_str()
            }) {
                continue;
            }
            let stream = stream_coverage
                .get_mut(&pair)
                .expect("stream coverage initialized for each selected series");
            if stream
                .available_through
                .as_ref()
                .is_none_or(|current| observed_at > *current)
            {
                stream.available_through = Some(observed_at.clone());
            }
            if let Some((column, _, _source_unit)) = header_map
                .iter()
                .find(|(_, index, _)| index == variable_index)
            {
                ensure!(
                    record.len() > *column,
                    "row {} has fewer columns than header in {name}",
                    summary.rows
                );
                let (value, _source_value) = parse_value(record.get(*column).unwrap())
                    .with_context(|| {
                        format!(
                            "row {} column {} ({})",
                            summary.rows,
                            column + 1,
                            variable.code
                        )
                    })?;
                staged.push(StagedObservation {
                    station_number: pair.0.clone(),
                    variable: pair.1.clone(),
                    observed_at,
                    version: "provider_raw".to_owned(),
                    value,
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
    use std::{
        fs,
        net::{TcpListener, TcpStream},
        sync::mpsc,
    };

    type MockReply = (String, Vec<(String, String)>, Vec<u8>);

    fn runs() -> PathBuf {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn fresh_path(ext: &str) -> PathBuf {
        runs().join(format!(
            "inmet-contract-{}-{}.{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap(),
            ext
        ))
    }

    fn zip_bytes() -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("sample.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"archive payload").unwrap();
        zip.finish().unwrap().into_inner()
    }

    fn fixture_archive() -> DownloadedArchive {
        let path = fresh_path("zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "INMET_A001_2025.csv",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(include_bytes!("../../tests/fixtures/inmet-2025-a001.csv"))
            .unwrap();
        zip.finish().unwrap();
        let size = fs::metadata(&path).unwrap().len();
        DownloadedArchive {
            path,
            size,
            sha256: String::new(),
        }
    }

    #[test]
    fn hourly_import_registers_canonical_rain_and_covers_only_the_checked_source_year_scope() {
        let db_path = fresh_path("sqlite");
        let mut connection = db::open(&db_path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        db::clear_staging(&connection).unwrap();
        let archive = fixture_archive();
        let stations = HashSet::from(["A001".to_owned()]);
        let start = NaiveDate::from_ymd_opt(2024, 12, 31).unwrap();
        let parsed = parse_archive(
            &mut connection,
            &archive,
            Some(&stations),
            &[0],
            Some(start),
            &HashMap::new(),
            start,
            2025,
            false,
        )
        .unwrap();
        assert_eq!(parsed.checked_coverage.len(), 1);
        assert_eq!(parsed.checked_coverage[0].station_number, "inmet:A001");
        assert_eq!(parsed.checked_coverage[0].variable, "rain");
        let observations:Vec<(String,String,String,Option<f64>)>=connection.prepare("SELECT station_number,variable,observed_at,value FROM temp.staged_observation ORDER BY observed_at").unwrap().query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(observations.len(), 2);
        assert_eq!(
            observations[0],
            (
                "inmet:A001".into(),
                "rain".into(),
                "2024-12-31T21:00:00.000000000-03:00".into(),
                Some(0.0)
            )
        );
        let result =
            db::apply_staged_import(&mut connection, &parsed.counts, &parsed.checked_coverage)
                .unwrap();
        assert_eq!(result.inserted, 2);

        let again = parse_archive(
            &mut connection,
            &archive,
            Some(&stations),
            &[0],
            Some(start),
            &HashMap::new(),
            start,
            2025,
            false,
        )
        .unwrap();
        assert!(again.checked_coverage.is_empty());
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM temp.staged_observation", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let refreshed = parse_archive(
            &mut connection,
            &archive,
            Some(&stations),
            &[0],
            Some(start),
            &HashMap::new(),
            start,
            2025,
            true,
        )
        .unwrap();
        assert_eq!(refreshed.checked_coverage.len(), 1);
        assert_eq!(
            db::apply_staged_import(
                &mut connection,
                &refreshed.counts,
                &refreshed.checked_coverage
            )
            .unwrap()
            .updated,
            2
        );
        let _ = fs::remove_file(archive.path);
        drop(connection);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn resumed_download_uses_only_a_local_validator_sidecar() {
        let payload = zip_bytes();
        let split = payload.len() / 2;
        let total = payload.len();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let rest = payload[split..].to_vec();
        let first = payload[..split].to_vec();
        let server = thread::spawn(move || {
            for (status, range, body, declared) in [
                ("200 OK", None, first, total),
                (
                    "206 Partial Content",
                    Some(format!("bytes {}-{}/{}", split, total - 1, total)),
                    rest,
                    total - split,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                tx.send(request).unwrap();
                write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {declared}\r\nETag: \"v1\"\r\nConnection: close\r\n").unwrap();
                if let Some(range) = range {
                    write!(stream, "Content-Range: {range}\r\n").unwrap();
                }
                write!(stream, "\r\n").unwrap();
                stream.write_all(&body).unwrap();
                stream.shutdown(std::net::Shutdown::Both).ok();
            }
        });
        let dir = runs().join(format!(
            "inmet-resume-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let database = db::open(&dir.join("test.sqlite")).unwrap();
        let client = client().unwrap();
        let mut limiter = RateLimiter::with_interval(Duration::ZERO);
        let archive = download_archive_from_url(
            &client,
            &mut limiter,
            "test-run",
            2025,
            &dir,
            &format!("http://{address}/archive.zip"),
        )
        .unwrap();
        let requests = rx.iter().take(2).collect::<Vec<_>>();
        server.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].to_ascii_lowercase().contains("range:"));
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains(&format!("range: bytes={split}-"))
        );
        assert_eq!(fs::read(&archive.path).unwrap(), payload);
        assert!(db::read_resume_info(&archive.path).unwrap().is_some());
        db::remove_resume_sidecar(&archive.path).unwrap();
        assert!(db::read_resume_info(&archive.path).unwrap().is_none());
        assert_eq!(database.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('request','http_attempt','manifest','sync_state')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        drop(database);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ignored_range_response_restarts_from_the_full_archive() {
        let payload = zip_bytes();
        let split = payload.len() / 2;
        let dir = runs().join(format!(
            "inmet-ignored-range-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let partial = dir.join("2025.zip.part");
        fs::write(&partial, &payload[..split]).unwrap();
        db::write_resume_info(
            &partial,
            &db::ResumeInfo {
                etag: Some("\"v1\"".to_owned()),
                expected_size: Some(payload.len() as u64),
                ..db::ResumeInfo::default()
            },
        )
        .unwrap();
        let (url, server) =
            spawn_mock_server(vec![mock_reply("200 OK", &[("ETag", "\"v1\"")], &payload)]);
        let archive = download_archive_from_url(
            &client().unwrap(),
            &mut RateLimiter::with_interval(Duration::ZERO),
            "test-run",
            2025,
            &dir,
            &url,
        )
        .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].to_ascii_lowercase().contains("range: bytes="));
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("if-range: \"v1\"")
        );
        assert_eq!(fs::read(&archive.path).unwrap(), payload);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_validator_during_partial_response_restarts_from_zero() {
        let payload = zip_bytes();
        let split = payload.len() / 2;
        let dir = runs().join(format!(
            "inmet-changed-range-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let partial = dir.join("2025.zip.part");
        fs::write(&partial, &payload[..split]).unwrap();
        db::write_resume_info(
            &partial,
            &db::ResumeInfo {
                etag: Some("\"v1\"".to_owned()),
                expected_size: Some(payload.len() as u64),
                ..db::ResumeInfo::default()
            },
        )
        .unwrap();
        let (url, server) = spawn_mock_server(vec![
            mock_reply(
                "206 Partial Content",
                &[
                    (
                        "Content-Range",
                        &format!(
                            "bytes {split}-{}/{total}",
                            payload.len() - 1,
                            total = payload.len()
                        ),
                    ),
                    ("ETag", "\"v2\""),
                ],
                &payload[split..],
            ),
            mock_reply("200 OK", &[("ETag", "\"v2\"")], &payload),
        ]);
        let archive = download_archive_from_url(
            &client().unwrap(),
            &mut RateLimiter::with_interval(Duration::ZERO),
            "test-run",
            2025,
            &dir,
            &url,
        )
        .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].to_ascii_lowercase().contains("range: bytes="));
        assert!(!requests[1].to_ascii_lowercase().contains("range:"));
        assert_eq!(fs::read(&archive.path).unwrap(), payload);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn http_416_confirms_unchanged_complete_archive_and_restarts_changed_validator() {
        for changed_validator in [false, true] {
            let payload = zip_bytes();
            let total = payload.len();
            let dir = runs().join(format!(
                "inmet-416-{}-{}-{}",
                std::process::id(),
                Utc::now().timestamp_nanos_opt().unwrap(),
                changed_validator
            ));
            fs::create_dir_all(&dir).unwrap();
            let partial = dir.join("2025.zip.part");
            fs::write(&partial, &payload).unwrap();
            db::write_resume_info(
                &partial,
                &db::ResumeInfo {
                    etag: Some("\"v1\"".to_owned()),
                    expected_size: None,
                    ..db::ResumeInfo::default()
                },
            )
            .unwrap();
            let etag = if changed_validator {
                "\"v2\""
            } else {
                "\"v1\""
            };
            let mut replies = vec![mock_reply(
                "416 Range Not Satisfiable",
                &[
                    ("Content-Range", &format!("bytes */{total}")),
                    ("ETag", etag),
                ],
                b"",
            )];
            if changed_validator {
                replies.push(mock_reply("200 OK", &[("ETag", "\"v2\"")], &payload));
            }
            let (url, server) = spawn_mock_server(replies);
            let archive = download_archive_from_url(
                &client().unwrap(),
                &mut RateLimiter::with_interval(Duration::ZERO),
                "test-run",
                2025,
                &dir,
                &url,
            )
            .unwrap();
            let requests = server.join().unwrap();
            assert_eq!(requests.len(), if changed_validator { 2 } else { 1 });
            assert!(requests[0].to_ascii_lowercase().contains("range:"));
            if changed_validator {
                assert!(!requests[1].to_ascii_lowercase().contains("range:"));
            }
            assert_eq!(fs::read(&archive.path).unwrap(), payload);
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn exhausted_retries_leave_retrieval_coverage_empty() {
        let dir = runs().join(format!(
            "inmet-retry-failure-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let (url, server) = spawn_mock_server(
            (0..=MAX_RETRIES)
                .map(|_| mock_reply("503 Service Unavailable", &[("Retry-After", "0")], b""))
                .collect(),
        );
        let database = db::open(&dir.join("test.sqlite")).unwrap();
        let error = download_archive_from_url(
            &client().unwrap(),
            &mut RateLimiter::with_interval(Duration::ZERO),
            "test-run",
            2025,
            &dir,
            &url,
        )
        .unwrap_err();
        assert!(error.to_string().contains("503"));
        assert_eq!(server.join().unwrap().len(), (MAX_RETRIES + 1) as usize);
        let coverage: i64 = database
            .query_row("SELECT count(*) FROM retrieval_coverage", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(coverage, 0);
        drop(database);
        let _ = fs::remove_dir_all(dir);
    }

    fn read_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            let n = stream.read(&mut buffer).unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&buffer[..n]);
            if request.windows(4).any(|v| v == b"\r\n\r\n") {
                return String::from_utf8_lossy(&request).into_owned();
            }
        }
    }

    fn mock_reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> MockReply {
        (
            status.to_owned(),
            headers
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            body.to_vec(),
        )
    }

    fn spawn_mock_server(replies: Vec<MockReply>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                requests.push(read_request(&mut stream));
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n",
                    body.len()
                )
                .unwrap();
                for (key, value) in headers {
                    write!(stream, "{key}: {value}\r\n").unwrap();
                }
                write!(stream, "Connection: close\r\n\r\n").unwrap();
                stream.write_all(&body).unwrap();
                stream.shutdown(std::net::Shutdown::Both).unwrap();
            }
            requests
        });
        (format!("http://{address}/archive.zip"), server)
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
    refresh: bool,
) -> Result<FetchResult> {
    let mode = mode_arg.to_ascii_lowercase();
    ensure!(
        mode == "historical" || mode == "incremental",
        "--mode must be historical or incremental"
    );
    let selected_stations = parse_stations(stations_arg)?;
    let selected_variables = parse_variables(variables_arg)?;
    db::seed_variables(connection, &VARIABLES)?;

    let today = db::today(connection)?;
    let start_spec = parse_start(start_arg)?;
    let end = resolve_end(end_arg, today)?;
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
        let catalog = download_archive(&http, &mut limiter, request_id, year, &downloads_dir)?;
        scan_archive_stations(&catalog.path, connection)
            .context("building station list from the current INMET annual archive")?;
        station_codes.extend(db::known_station_codes(connection)?);
        station_codes.sort();
        station_codes.dedup();
        ensure!(
            !station_codes.is_empty(),
            "INMET current archive and local database contain no automatic stations"
        );
        preloaded = Some(catalog);
    }

    for station_code in &station_codes {
        for index in &selected_variables {
            let variable = &VARIABLES[*index];
            let station_number = format!("inmet:{station_code}");
            let registered: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM station_variables WHERE station_number=?1 AND variable=?2)",
                rusqlite::params![station_number, variable.code],
                |row| row.get(0),
            )?;
            if registered {
                db::ensure_station_variable(
                    connection,
                    &station_number,
                    variable.code,
                    variable.interval,
                    variable.statistic,
                )?;
            }
        }
    }

    let end_exclusive = end.succ_opt().context("end date cannot be advanced")?;
    let (default_start, starts) = match start_spec {
        StartSpec::Date(date) => (Some(date), HashMap::new()),
        StartSpec::Latest => (
            None,
            resolve_latest_starts(
                connection,
                &station_codes,
                &selected_variables,
                end_exclusive,
            )?,
        ),
    };
    let minimum_start = validate_resolved_starts(default_start, &starts, end)?;
    let years = if minimum_start > end {
        Vec::new()
    } else {
        source_archive_years(connection, minimum_start, end)?
    };
    let selected_variable_names = selected_variables
        .iter()
        .map(|index| VARIABLES[*index].code.to_owned())
        .collect::<Vec<_>>();
    let mut warnings = incremental_warnings(
        &mode,
        default_start,
        selected_stations.as_ref(),
        &station_codes,
        &starts,
        end,
    );
    let mut counts = ImportCounts::default();
    let mut seen_stations = HashSet::new();
    let mut available_coverage = HashMap::<(String, String), Option<String>>::new();
    let mut retrieved_years = 0usize;

    for year in &years {
        if let Some(stations) = selected_stations.as_ref()
            && !selected_scope_has_gaps(
                connection,
                stations,
                &selected_variables,
                default_start,
                &starts,
                end,
                *year,
                refresh,
            )?
        {
            continue;
        }
        let archive = if preloaded.as_ref().is_some_and(|value| {
            value.path.file_name().and_then(|name| name.to_str())
                == Some(format!("{year}.zip.part").as_str())
        }) {
            preloaded.take().unwrap()
        } else {
            download_archive(&http, &mut limiter, request_id, *year, &downloads_dir)?
        };
        let parsed = parse_archive(
            connection,
            &archive,
            selected_stations.as_ref(),
            &selected_variables,
            default_start,
            &starts,
            end,
            *year,
            refresh,
        )?;
        let applied = db::apply_staged_import(connection, &parsed.counts, &parsed.checked_coverage)
            .context("committing INMET observations and checked coverage")?;
        add_counts(&mut counts, &applied);
        seen_stations.extend(parsed.matched_stations.iter().cloned());
        for item in parsed.stream_coverage {
            let current = available_coverage
                .entry((item.station_code, item.variable_code))
                .or_insert(None);
            if item
                .available_through
                .as_ref()
                .is_some_and(|available| current.as_ref().is_none_or(|old| available > old))
            {
                *current = item.available_through;
            }
        }
        println!(
            "year={year} sha256={} source_rows={} inserted={} updated={} missing={}",
            archive.sha256,
            parsed.counts.parsed_rows,
            applied.inserted,
            applied.updated,
            applied.missing
        );
        db::remove_resume_sidecar(&archive.path)?;
        fs::remove_file(&archive.path).with_context(|| {
            format!(
                "removing successfully imported temporary archive {}",
                archive.path.display()
            )
        })?;
        retrieved_years += 1;
    }

    if retrieved_years == 0 {
        if let Some(selected) = &selected_stations {
            seen_stations.extend(selected.iter().cloned());
        }
        if let Some(archive) = preloaded.take() {
            db::remove_resume_sidecar(&archive.path)?;
            let _ = fs::remove_file(archive.path);
        }
    }
    if retrieved_years > 0
        && let Some(selected) = &selected_stations
    {
        let missing = selected
            .difference(&seen_stations)
            .cloned()
            .collect::<Vec<_>>();
        ensure!(
            missing.is_empty(),
            "no station CSV was found for {} requested station(s) in the selected source years: {}",
            missing.len(),
            missing.join(", ")
        );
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
    warnings.sort();
    warnings.dedup();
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

fn resolve_end(value: &str, today: NaiveDate) -> Result<NaiveDate> {
    let end = if value.eq_ignore_ascii_case("now") {
        today
    } else {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .with_context(|| format!("invalid --end date {value:?}; use YYYY-MM-DD or now"))?
    };
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current database-timezone date {today}"
    );
    Ok(end)
}

fn source_archive_years(
    connection: &Connection,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<i32>> {
    let local_start = db::midnight_boundary(connection, start)?;
    let local_end = db::midnight_boundary(
        connection,
        end.succ_opt().context("end date cannot be advanced")?,
    )?;
    let first = DateTime::parse_from_rfc3339(&local_start)?.with_timezone(&Utc);
    let exclusive = DateTime::parse_from_rfc3339(&local_end)?.with_timezone(&Utc);
    let last = exclusive
        .checked_sub_signed(chrono::Duration::nanoseconds(1))
        .context("requested source interval is empty")?;
    ensure!(
        first.year() >= 2000,
        "INMET source year {} is before the available archive period (2000 onward)",
        first.year()
    );
    Ok((first.year()..=last.year()).collect())
}

#[allow(clippy::too_many_arguments)]
fn selected_scope_has_gaps(
    connection: &Connection,
    stations: &HashSet<String>,
    variables: &[usize],
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
    year: i32,
    refresh: bool,
) -> Result<bool> {
    let year_start =
        db::normalize_observed_at(connection, &format!("{year}-01-01T00:00:00Z"), None)?;
    let year_end =
        db::normalize_observed_at(connection, &format!("{}-01-01T00:00:00Z", year + 1), None)?;
    let request_end = db::midnight_boundary(
        connection,
        end.succ_opt().context("end date cannot be advanced")?,
    )?;
    for station in stations {
        for index in variables {
            let variable = &VARIABLES[*index];
            let start = starts
                .get(&(station.clone(), variable.code.to_owned()))
                .copied()
                .or(default_start)
                .context("missing resolved start for station series")?;
            let scope_start = db::midnight_boundary(connection, start)?.max(year_start.clone());
            let scope_end = request_end.clone().min(year_end.clone());
            if scope_start < scope_end
                && !db::uncovered_periods(
                    connection,
                    &format!("inmet:{station}"),
                    variable.code,
                    &scope_start,
                    &scope_end,
                    refresh,
                )?
                .is_empty()
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn resolve_latest_starts(
    connection: &Connection,
    stations: &[String],
    variables: &[usize],
    end_exclusive: NaiveDate,
) -> Result<HashMap<(String, String), NaiveDate>> {
    let mut starts = HashMap::new();
    let mut missing = Vec::new();
    for station in stations {
        for index in variables {
            let variable = &VARIABLES[*index];
            match db::latest_coverage_end(connection, &format!("inmet:{station}"), variable.code)? {
                Some(value) => {
                    let date = NaiveDate::parse_from_str(
                        value.get(..10).context("coverage boundary has no date")?,
                        "%Y-%m-%d",
                    )
                    .with_context(|| format!("invalid coverage boundary {value:?}"))?
                    .min(end_exclusive);
                    starts.insert((station.clone(), variable.code.to_owned()), date);
                }
                None => missing.push(format!("{station}/{}", variable.code)),
            }
        }
    }
    ensure!(
        missing.is_empty(),
        "--start latest has no successful coverage for {} selected station series ({}); provide an explicit start date",
        missing.len(),
        missing
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(starts)
}

fn validate_resolved_starts(
    default_start: Option<NaiveDate>,
    starts: &HashMap<(String, String), NaiveDate>,
    end: NaiveDate,
) -> Result<NaiveDate> {
    let minimum = default_start
        .or_else(|| starts.values().copied().min())
        .context("no stations or synchronization boundaries were resolved")?;
    ensure!(
        minimum.year() >= 2000,
        "INMET automatic annual archives are available from 2000; resolved start was {minimum}"
    );
    ensure!(
        minimum <= end.succ_opt().context("end date cannot be advanced")?,
        "resolved start {minimum} is beyond exclusive requested end after {end}"
    );
    for start in starts.values() {
        ensure!(
            *start <= end.succ_opt().context("end date cannot be advanced")?,
            "resolved latest boundary {start} is beyond requested end after {end}"
        );
    }
    Ok(minimum)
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
            "no source observations were found in the requested date range for {} selected station series; successfully checked archive scopes are still recorded as covered. Examples: {examples}",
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
            "INMET source observations end before requested end {requested_end} for {} selected station series; checked archive scopes are still recorded as covered. Publication may lag. Examples: {examples}",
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
        let mut connection = db::open(&path).unwrap();
        db::seed_variables(&connection, &VARIABLES).unwrap();
        let station_number = db::store_station(
            &connection,
            &Station {
                code: "A001".to_owned(),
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
        db::ensure_station_variable(
            &connection,
            &station_number,
            VARIABLES[0].code,
            VARIABLES[0].interval,
            VARIABLES[0].statistic,
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        let start =
            db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2025, 1, 1).unwrap())
                .unwrap();
        let end = db::midnight_boundary(&connection, NaiveDate::from_ymd_opt(2025, 1, 2).unwrap())
            .unwrap();
        db::apply_staged_import(
            &mut connection,
            &ImportCounts::default(),
            &[CheckedCoverage {
                station_number,
                variable: VARIABLES[0].code.to_owned(),
                start,
                end,
            }],
        )
        .unwrap();
        let selected_variable = [0];
        let request_end = NaiveDate::from_ymd_opt(2025, 1, 3).unwrap();
        let a001_start = resolve_latest_starts(
            &connection,
            &["A001".to_owned()],
            &selected_variable,
            request_end,
        )
        .unwrap();
        assert_eq!(
            a001_start.get(&("A001".to_owned(), VARIABLES[0].code.to_owned())),
            Some(&NaiveDate::from_ymd_opt(2025, 1, 2).unwrap())
        );
        let error = resolve_latest_starts(
            &connection,
            &["A001".to_owned(), "A002".to_owned()],
            &selected_variable,
            request_end,
        )
        .unwrap_err();
        assert!(error.to_string().contains("A002/rain"));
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
                NaiveDate::from_ymd_opt(2025, 2, 4).unwrap(),
            ),
        ]);
        assert!(
            validate_resolved_starts(None, &starts, end)
                .unwrap_err()
                .to_string()
                .contains(
                    "resolved latest boundary 2025-02-04 is beyond requested end after 2025-02-02"
                )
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
        assert!(warnings[1].contains("Publication may lag"));
    }

    #[test]
    fn accepts_station_codes_with_leading_zeroes_and_rejects_unknown_variables() {
        assert_eq!(
            parse_stations("A001, 0007").unwrap().unwrap(),
            HashSet::from(["A001".to_owned(), "0007".to_owned()])
        );
        assert!(parse_stations("all,A001").is_err());
        assert_eq!(parse_variables("rain").unwrap(), vec![0]);
        assert!(parse_variables("rain_hourly").is_err());
        assert!(parse_variables("precipitation_total").is_err());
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

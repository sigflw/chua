use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

pub const PRODUCT: &str = "inmet-automatic-annual";

pub struct RunLock {
    _file: File,
}

pub fn acquire_run_lock(database: &Path) -> Result<RunLock> {
    ensure_not_reference_database(database)?;
    let canonical_database = normalized_path(database)?;
    let lock_path = run_lock_path(&canonical_database);
    if let Some(parent) = lock_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening run lock {}", lock_path.display()))?;
    file.try_lock().with_context(|| {
        format!(
            "another retrieval is already using this database (lock {})",
            lock_path.display()
        )
    })?;
    Ok(RunLock { _file: file })
}

fn run_lock_path(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(".run.lock");
    PathBuf::from(name)
}

#[derive(Clone, Copy, Debug)]
pub struct Variable {
    pub code: &'static str,
    pub unit: &'static str,
    pub interval: &'static str,
    pub statistic: &'static str,
    pub description: &'static str,
}

#[derive(Clone, Debug)]
pub struct Station {
    pub code: String,
    pub name: Option<String>,
    pub municipality: Option<String>,
    pub region: Option<String>,
    pub uf: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub elevation_m: Option<f64>,
    pub founded_on: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StagedObservation {
    pub series_id: i64,
    pub observed_at: String,
    pub source_record_key: String,
    pub source_time: String,
    pub time_basis: String,
    pub value: Option<f64>,
    pub source_value: String,
    pub source_unit: String,
    pub quality_flags: String,
    pub request_id: String,
    pub imported_at: String,
}

#[derive(Clone, Debug)]
pub struct Coverage {
    pub series_id: i64,
    pub first_at: String,
    pub last_at: String,
    pub rows: u64,
}

#[derive(Clone, Debug)]
pub struct CheckedCoverage {
    pub series_id: i64,
    pub requested_start: String,
    pub checked_through: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportCounts {
    pub parsed_rows: u64,
    pub inserted: u64,
    pub updated: u64,
    pub missing: u64,
    pub rejected: u64,
    pub fetched_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ResumeInfo {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub expected_size: Option<u64>,
}

pub fn open(path: &Path) -> Result<Connection> {
    ensure_not_reference_database(path)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating database directory {}", parent.display()))?;
    }
    let connection =
        Connection::open(path).with_context(|| format!("opening database {}", path.display()))?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.pragma_update(None, "cache_size", -20_000)?;
    connection.pragma_update(None, "temp_store", "FILE")?;
    initialize_schema(&connection)?;
    Ok(connection)
}

fn ensure_not_reference_database(path: &Path) -> Result<()> {
    let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join("scratch/history.sqlite");
    let candidate = normalized_path(path)?;
    let reference = normalized_path(&reference)?;
    if candidate == reference {
        bail!(
            "refusing to modify the reference database {}; choose a fresh application database",
            path.display()
        );
    }
    Ok(())
}

fn normalized_path(path: &Path) -> Result<std::path::PathBuf> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let Some(parent) = absolute.parent() else {
        return Ok(absolute);
    };
    let Some(file_name) = absolute.file_name() else {
        return Ok(absolute);
    };
    Ok(parent
        .canonicalize()
        .map(|parent| parent.join(file_name))
        .unwrap_or(absolute))
}

fn initialize_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS provider (
             provider_code TEXT PRIMARY KEY,
             provider_name TEXT NOT NULL,
             provider_type TEXT NOT NULL DEFAULT 'observation',
             is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
             base_url TEXT,
             created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
         );
         CREATE TABLE IF NOT EXISTS station (
             station_id INTEGER PRIMARY KEY,
             provider_code TEXT NOT NULL REFERENCES provider(provider_code),
             station_code TEXT NOT NULL,
             station_type TEXT NOT NULL,
             station_name TEXT NOT NULL,
             municipality TEXT,
             region TEXT,
             state TEXT,
             latitude REAL,
             longitude REAL,
             altitude_m REAL,
             provider_metadata_json TEXT NOT NULL DEFAULT '{}',
             created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             UNIQUE(provider_code, station_type, station_code)
         );
         CREATE TABLE IF NOT EXISTS variable (
             variable_code TEXT PRIMARY KEY,
             variable_name TEXT NOT NULL,
             default_unit TEXT NOT NULL,
             interval TEXT NOT NULL,
             statistic TEXT NOT NULL,
             description TEXT NOT NULL,
             provider_mapping_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS station_observed_variable (
             station_id INTEGER NOT NULL REFERENCES station(station_id) ON DELETE CASCADE,
             variable_code TEXT NOT NULL REFERENCES variable(variable_code),
             PRIMARY KEY(station_id, variable_code)
         );
         CREATE TABLE IF NOT EXISTS observed_series (
             series_id INTEGER PRIMARY KEY,
             station_id INTEGER NOT NULL REFERENCES station(station_id),
             product TEXT NOT NULL,
             variable_code TEXT NOT NULL REFERENCES variable(variable_code),
             interval TEXT NOT NULL,
             statistic TEXT NOT NULL,
             consistency TEXT NOT NULL,
             time_basis TEXT NOT NULL,
             state TEXT NOT NULL DEFAULT 'raw' CHECK (state IN ('raw', 'curated', 'approved')),
             created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             UNIQUE(station_id, product, variable_code, interval, statistic, consistency, time_basis, state)
         );
         CREATE TABLE IF NOT EXISTS request (
             request_id TEXT PRIMARY KEY,
             provider TEXT NOT NULL,
             station_type TEXT NOT NULL,
             stations_json TEXT NOT NULL,
             variables_json TEXT NOT NULL,
             mode TEXT NOT NULL,
             original_start TEXT NOT NULL,
             original_end TEXT NOT NULL,
             resolved_start_json TEXT,
             resolved_end TEXT,
             status TEXT NOT NULL,
             started_at TEXT NOT NULL,
             request_window_days INTEGER CHECK (request_window_days IS NULL OR request_window_days >= 3),
             completed_at TEXT,
             results_json TEXT,
             error TEXT
         );
         CREATE TABLE IF NOT EXISTS http_attempt (
             attempt_id INTEGER PRIMARY KEY,
             request_id TEXT NOT NULL REFERENCES request(request_id),
             manifest_id INTEGER,
             method TEXT NOT NULL,
             url TEXT NOT NULL,
             attempt_number INTEGER NOT NULL,
             range_start INTEGER,
             range_end INTEGER,
             status_code INTEGER,
             error TEXT,
             response_bytes INTEGER NOT NULL DEFAULT 0,
             started_at TEXT NOT NULL,
             completed_at TEXT
         );
         CREATE TABLE IF NOT EXISTS manifest (
             manifest_id INTEGER PRIMARY KEY,
             request_id TEXT NOT NULL REFERENCES request(request_id),
             provider TEXT NOT NULL,
             product TEXT NOT NULL,
             artifact_key TEXT NOT NULL,
             requested_start TEXT NOT NULL,
             requested_end TEXT NOT NULL,
             actual_start TEXT,
             actual_end TEXT,
             local_path TEXT NOT NULL,
             etag TEXT,
             last_modified TEXT,
             expected_size INTEGER,
             sha256 TEXT,
             status TEXT NOT NULL,
             counts_json TEXT,
             error TEXT,
             created_at TEXT NOT NULL,
             completed_at TEXT
         );
         CREATE TABLE IF NOT EXISTS publication_coverage (
             manifest_id INTEGER NOT NULL REFERENCES manifest(manifest_id),
             series_id INTEGER NOT NULL REFERENCES observed_series(series_id),
             first_observed_at TEXT NOT NULL,
             last_observed_at TEXT NOT NULL,
             source_rows INTEGER NOT NULL,
             PRIMARY KEY(manifest_id, series_id)
         );
         CREATE TABLE IF NOT EXISTS observed_value (
             series_id INTEGER NOT NULL REFERENCES observed_series(series_id),
             observed_at TEXT NOT NULL,
             source_record_key TEXT NOT NULL DEFAULT '',
             source_time TEXT NOT NULL,
             time_basis TEXT NOT NULL,
             value REAL,
             source_value TEXT NOT NULL,
             source_unit TEXT NOT NULL,
             quality_flags TEXT NOT NULL DEFAULT '[]',
             import_request_id TEXT NOT NULL REFERENCES request(request_id),
             imported_at TEXT NOT NULL,
             PRIMARY KEY(series_id, observed_at, source_record_key)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS sync_state (
             series_id INTEGER PRIMARY KEY REFERENCES observed_series(series_id),
             last_successful_start TEXT NOT NULL,
             last_successful_end TEXT NOT NULL,
             request_id TEXT NOT NULL REFERENCES request(request_id)
         );
         CREATE INDEX IF NOT EXISTS observed_value_time_idx ON observed_value(observed_at);
         CREATE INDEX IF NOT EXISTS request_status_idx ON request(status, started_at);
         CREATE INDEX IF NOT EXISTS manifest_artifact_idx ON manifest(provider, product, artifact_key, created_at);
         INSERT INTO provider(provider_code, provider_name, base_url)
             VALUES ('inmet', 'Instituto Nacional de Meteorologia', 'https://portal.inmet.gov.br')
             ON CONFLICT(provider_code) DO NOTHING;
         COMMIT;",
    )
    .context("creating SQLite schema")?;
    Ok(())
}

pub fn reconcile_abandoned(connection: &Connection) -> Result<()> {
    let now = now_text();
    connection.execute(
        "UPDATE http_attempt SET error=COALESCE(error, 'interrupted: process ended before attempt completion'),
         completed_at=?1 WHERE completed_at IS NULL AND request_id IN
         (SELECT request_id FROM request WHERE status IN ('resolving', 'running'))",
        [&now],
    )?;
    connection.execute(
        "UPDATE manifest SET status='failed',
         error=COALESCE(error, 'interrupted: process ended during download or import')
         WHERE status IN ('downloading', 'importing') AND request_id IN
         (SELECT request_id FROM request WHERE status IN ('resolving', 'running'))",
        [],
    )?;
    connection.execute(
        "UPDATE request SET status='interrupted',
         error=COALESCE(error, 'interrupted: abandoned work reconciled by a later run'),
         completed_at=?1 WHERE status IN ('resolving', 'running')",
        [&now],
    )?;
    Ok(())
}

pub fn request_id() -> String {
    let now = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    format!("{now}-{}", std::process::id())
}

pub fn now_text() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[allow(clippy::too_many_arguments)]
pub fn create_request(
    connection: &Connection,
    request_id: &str,
    provider: &str,
    station_type: &str,
    stations_json: &str,
    variables_json: &str,
    mode: &str,
    original_start: &str,
    original_end: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO request(request_id, provider, station_type, stations_json, variables_json,
         mode, original_start, original_end, status, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'resolving', ?9)",
        params![
            request_id,
            provider,
            station_type,
            stations_json,
            variables_json,
            mode,
            original_start,
            original_end,
            now_text()
        ],
    )?;
    Ok(())
}

pub fn update_resolution(
    connection: &Connection,
    request_id: &str,
    starts_json: &str,
    end: &str,
    warnings_json: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE request SET resolved_start_json = ?2, resolved_end = ?3,
         status = 'running', results_json = ?4 WHERE request_id = ?1",
        params![request_id, starts_json, end, warnings_json],
    )?;
    Ok(())
}

pub fn finish_request(
    connection: &Connection,
    request_id: &str,
    status: &str,
    results_json: Option<&str>,
    error: Option<&str>,
) -> Result<()> {
    connection.execute(
        "UPDATE request SET status = ?2, completed_at = ?3,
         results_json = COALESCE(?4, results_json), error = ?5 WHERE request_id = ?1",
        params![request_id, status, now_text(), results_json, error],
    )?;
    Ok(())
}

pub fn seed_variables(connection: &Connection, variables: &[Variable]) -> Result<()> {
    let transaction = connection.unchecked_transaction()?;
    {
        let mut statement = transaction.prepare_cached(
            "INSERT INTO variable(variable_code, variable_name, default_unit, interval, statistic,
             description, provider_mapping_json)
             VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(variable_code) DO UPDATE SET default_unit=excluded.default_unit,
             interval=excluded.interval,
             statistic=excluded.statistic, description=excluded.description,
             provider_mapping_json=excluded.provider_mapping_json",
        )?;
        for variable in variables {
            let mapping =
                serde_json::json!({"inmet-automatic-annual": "verified annual CSV header"});
            statement.execute(params![
                variable.code,
                variable.unit,
                variable.interval,
                variable.statistic,
                variable.description,
                mapping.to_string()
            ])?;
        }
    }
    transaction.commit()?;
    Ok(())
}

pub fn store_station(connection: &Connection, station: &Station) -> Result<i64> {
    store_station_for(connection, "inmet", "automatic", PRODUCT, station)
}

pub fn register_provider(
    connection: &Connection,
    provider_code: &str,
    name: &str,
    base_url: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO provider(provider_code, provider_name, base_url) VALUES (?1, ?2, ?3)
         ON CONFLICT(provider_code) DO UPDATE SET
         provider_name=excluded.provider_name, base_url=excluded.base_url",
        params![provider_code, name, base_url],
    )?;
    Ok(())
}

pub fn seed_variable(
    connection: &Connection,
    code: &str,
    unit: &str,
    interval: &str,
    statistic: &str,
    description: &str,
    provider_mapping_json: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO variable(variable_code, variable_name, default_unit, interval, statistic,
         description, provider_mapping_json)
         VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(variable_code) DO NOTHING",
        params![
            code,
            unit,
            interval,
            statistic,
            description,
            provider_mapping_json
        ],
    )?;
    let stored: (String, String, String, String) = connection.query_row(
        "SELECT default_unit, interval, statistic, description
         FROM variable WHERE variable_code=?1",
        [code],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    anyhow::ensure!(
        stored
            == (
                unit.to_owned(),
                interval.to_owned(),
                statistic.to_owned(),
                description.to_owned()
            ),
        "source metadata for observation variable {code} changed; refusing to merge distinct meanings"
    );
    Ok(())
}

pub fn store_station_for(
    connection: &Connection,
    provider_code: &str,
    station_type: &str,
    product: &str,
    station: &Station,
) -> Result<i64> {
    let metadata = serde_json::json!({
        "founded_on": station.founded_on,
        "source_product": product
    });
    let station_name = station
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(&station.code);
    connection.execute(
        "INSERT INTO station(provider_code, station_code, station_type, station_name,
         municipality, region, state, latitude, longitude, altitude_m, provider_metadata_json,
         updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(provider_code, station_type, station_code) DO UPDATE SET
         station_name=COALESCE(NULLIF(excluded.station_name, excluded.station_code), station.station_name),
         municipality=COALESCE(excluded.municipality, station.municipality),
         region=COALESCE(excluded.region, station.region),
         state=COALESCE(excluded.state, station.state), latitude=COALESCE(excluded.latitude, station.latitude),
         longitude=COALESCE(excluded.longitude, station.longitude),
         altitude_m=COALESCE(excluded.altitude_m, station.altitude_m),
         provider_metadata_json=excluded.provider_metadata_json, updated_at=excluded.updated_at",
        params![
            provider_code,
            station.code,
            station_type,
            station_name,
            station.municipality,
            station.region,
            station.uf,
            station.latitude,
            station.longitude,
            station.elevation_m,
            metadata.to_string(),
            now_text()
        ],
    )?;
    connection.query_row(
        "SELECT station_id FROM station WHERE provider_code=?1 AND station_type=?2 AND station_code=?3",
        params![provider_code, station_type, station.code],
        |row| row.get(0),
    ).context("reading station ID")
}

pub fn known_station_codes(connection: &Connection) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT station_code FROM station WHERE provider_code='inmet' AND station_type='automatic' ORDER BY station_code",
    )?;
    let codes = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(codes)
}

pub fn latest_for_series(
    connection: &Connection,
    station_code: &str,
    variable_code: &str,
) -> Result<Option<String>> {
    let value = connection
        .query_row(
            "SELECT date(s.last_successful_end) FROM sync_state s
             JOIN observed_series r ON r.series_id=s.series_id
             JOIN station t ON t.station_id=r.station_id
             WHERE t.provider_code='inmet' AND t.station_type='automatic'
               AND t.station_code=?1 AND r.product=?2 AND r.variable_code=?3
               AND r.state='raw'",
            params![station_code, PRODUCT, variable_code],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value)
}

#[allow(clippy::too_many_arguments)]
pub fn latest_for_series_identity(
    connection: &Connection,
    provider_code: &str,
    station_type: &str,
    station_code: &str,
    product: &str,
    variable_code: &str,
    interval: &str,
    statistic: &str,
    consistency: &str,
    time_basis: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT s.last_successful_end FROM sync_state s
             JOIN observed_series r ON r.series_id=s.series_id
             JOIN station t ON t.station_id=r.station_id
             WHERE t.provider_code=?1 AND t.station_type=?2 AND t.station_code=?3
               AND r.product=?4 AND r.variable_code=?5 AND r.interval=?6
               AND r.statistic=?7 AND r.consistency=?8 AND r.time_basis=?9
               AND r.state='raw'",
            params![
                provider_code,
                station_type,
                station_code,
                product,
                variable_code,
                interval,
                statistic,
                consistency,
                time_basis
            ],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn ensure_series(connection: &Connection, station_id: i64, variable: &Variable) -> Result<i64> {
    ensure_series_for(
        connection,
        station_id,
        PRODUCT,
        variable.code,
        variable.interval,
        variable.statistic,
        "as_published",
        "UTC",
    )
}

#[allow(clippy::too_many_arguments)]
pub fn ensure_series_for(
    connection: &Connection,
    station_id: i64,
    product: &str,
    variable_code: &str,
    interval: &str,
    statistic: &str,
    consistency: &str,
    time_basis: &str,
) -> Result<i64> {
    let transaction = connection.unchecked_transaction()?;
    transaction.execute(
        "INSERT OR IGNORE INTO observed_series(station_id, product, variable_code, interval,
         statistic, consistency, time_basis) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            station_id,
            product,
            variable_code,
            interval,
            statistic,
            consistency,
            time_basis
        ],
    )?;
    let series_id = transaction
        .query_row(
            "SELECT series_id FROM observed_series WHERE station_id=?1 AND product=?2
         AND variable_code=?3 AND interval=?4 AND statistic=?5 AND consistency=?6
         AND time_basis=?7 AND state='raw'",
            params![
                station_id,
                product,
                variable_code,
                interval,
                statistic,
                consistency,
                time_basis
            ],
            |row| row.get(0),
        )
        .context("reading series ID")?;
    transaction.execute(
        "INSERT OR IGNORE INTO station_observed_variable(station_id, variable_code)
         SELECT station_id, variable_code FROM observed_series WHERE series_id=?1",
        [series_id],
    )?;
    transaction.commit()?;
    Ok(series_id)
}

pub fn create_manifest(
    connection: &Connection,
    request_id: &str,
    year: i32,
    requested_start: &str,
    requested_end: &str,
    local_path: &str,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO manifest(request_id, provider, product, artifact_key, requested_start,
         requested_end, local_path, status, created_at)
         VALUES (?1, 'inmet', ?2, ?3, ?4, ?5, ?6, 'downloading', ?7)",
        params![
            request_id,
            PRODUCT,
            year.to_string(),
            requested_start,
            requested_end,
            local_path,
            now_text()
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

#[allow(clippy::too_many_arguments)]
pub fn create_provider_manifest(
    connection: &Connection,
    request_id: &str,
    provider: &str,
    product: &str,
    artifact_key: &str,
    requested_start: &str,
    requested_end: &str,
    local_path: &str,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO manifest(request_id, provider, product, artifact_key, requested_start,
         requested_end, local_path, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'downloading', ?8)",
        params![
            request_id,
            provider,
            product,
            artifact_key,
            requested_start,
            requested_end,
            local_path,
            now_text()
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

pub fn resume_info(connection: &Connection, year: i32, path: &str) -> Result<Option<ResumeInfo>> {
    let info = connection
        .query_row(
            "SELECT etag, last_modified, expected_size FROM manifest
             WHERE provider='inmet' AND product=?1 AND artifact_key=?2 AND local_path=?3
               AND status IN ('downloading', 'downloaded', 'importing', 'failed')
             ORDER BY manifest_id DESC LIMIT 1",
            params![PRODUCT, year.to_string(), path],
            |row| {
                Ok(ResumeInfo {
                    etag: row.get(0)?,
                    last_modified: row.get(1)?,
                    expected_size: row.get::<_, Option<i64>>(2)?.map(|v| v as u64),
                })
            },
        )
        .optional()?;
    Ok(info)
}

pub fn update_manifest_response(
    connection: &Connection,
    manifest_id: i64,
    etag: Option<&str>,
    last_modified: Option<&str>,
    expected_size: Option<u64>,
    status: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE manifest SET etag=COALESCE(?2, etag), last_modified=COALESCE(?3, last_modified),
         expected_size=COALESCE(?4, expected_size), status=?5 WHERE manifest_id=?1",
        params![
            manifest_id,
            etag,
            last_modified,
            expected_size.map(|v| v as i64),
            status
        ],
    )?;
    Ok(())
}

pub fn update_manifest_downloaded(
    connection: &Connection,
    manifest_id: i64,
    size: u64,
    sha256: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE manifest SET status='downloaded', expected_size=?2, sha256=?3, error=NULL
         WHERE manifest_id=?1",
        params![manifest_id, size as i64, sha256],
    )?;
    Ok(())
}

pub fn update_manifest_failure(
    connection: &Connection,
    manifest_id: i64,
    message: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE manifest SET status='failed', error=?2 WHERE manifest_id=?1",
        params![manifest_id, message],
    )?;
    Ok(())
}

pub fn update_manifest_parse_failure(
    connection: &Connection,
    manifest_id: i64,
    counts: &ImportCounts,
    message: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE manifest SET status='failed', counts_json=?2, error=?3 WHERE manifest_id=?1",
        params![manifest_id, serde_json::to_string(counts)?, message],
    )?;
    Ok(())
}

pub fn begin_attempt(
    connection: &Connection,
    request_id: &str,
    manifest_id: i64,
    url: &str,
    attempt_number: u32,
    range_start: Option<u64>,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO http_attempt(request_id, manifest_id, method, url, attempt_number,
         range_start, started_at) VALUES (?1, ?2, 'GET', ?3, ?4, ?5, ?6)",
        params![
            request_id,
            manifest_id,
            url,
            attempt_number,
            range_start.map(|v| v as i64),
            now_text()
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

pub fn begin_unlinked_attempt(
    connection: &Connection,
    request_id: &str,
    method: &str,
    url: &str,
    attempt_number: u32,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO http_attempt(request_id, method, url, attempt_number, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![request_id, method, url, attempt_number, now_text()],
    )?;
    Ok(connection.last_insert_rowid())
}

pub fn finish_attempt(
    connection: &Connection,
    attempt_id: i64,
    status_code: Option<u16>,
    error: Option<&str>,
    response_bytes: u64,
) -> Result<()> {
    connection.execute(
        "UPDATE http_attempt SET status_code=?2, error=?3, response_bytes=?4, completed_at=?5
         WHERE attempt_id=?1",
        params![
            attempt_id,
            status_code.map(i64::from),
            error,
            response_bytes as i64,
            now_text()
        ],
    )?;
    Ok(())
}

pub fn mark_manifest_importing(connection: &Connection, manifest_id: i64) -> Result<()> {
    connection.execute(
        "UPDATE manifest SET status='importing', error=NULL WHERE manifest_id=?1",
        [manifest_id],
    )?;
    Ok(())
}

pub fn clear_staging(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS staged_observation (
             series_id INTEGER NOT NULL,
             observed_at TEXT NOT NULL,
             source_record_key TEXT NOT NULL,
             source_time TEXT NOT NULL,
             time_basis TEXT NOT NULL,
             value REAL,
             source_value TEXT NOT NULL,
             source_unit TEXT NOT NULL,
             quality_flags TEXT NOT NULL,
             request_id TEXT NOT NULL,
             imported_at TEXT NOT NULL,
             PRIMARY KEY(series_id, observed_at, source_record_key)
         ) WITHOUT ROWID;
         DELETE FROM temp.staged_observation;",
    )?;
    Ok(())
}

pub fn stage_batch(connection: &mut Connection, rows: &[StagedObservation]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let transaction = connection.transaction()?;
    {
        let mut statement = transaction.prepare_cached(
            "INSERT INTO temp.staged_observation(series_id, observed_at, source_record_key,
             source_time, time_basis, value, source_value, source_unit, quality_flags, request_id,
             imported_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(series_id, observed_at, source_record_key) DO UPDATE SET
             source_time=excluded.source_time, value=excluded.value, source_value=excluded.source_value,
             time_basis=excluded.time_basis, source_unit=excluded.source_unit,
             quality_flags=excluded.quality_flags, request_id=excluded.request_id,
             imported_at=excluded.imported_at",
        )?;
        for row in rows {
            statement.execute(params![
                row.series_id,
                row.observed_at,
                row.source_record_key,
                row.source_time,
                row.time_basis,
                row.value,
                row.source_value,
                row.source_unit,
                row.quality_flags,
                row.request_id,
                row.imported_at
            ])?;
        }
    }
    transaction.commit()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_staged_import(
    connection: &mut Connection,
    request_id: &str,
    manifest_id: i64,
    counts: &ImportCounts,
    source_coverage: &[Coverage],
    checked_coverage: &[CheckedCoverage],
    actual_start: Option<&str>,
    actual_end: Option<&str>,
) -> Result<ImportCounts> {
    let transaction = connection.transaction()?;
    let staged: u64 =
        transaction.query_row("SELECT count(*) FROM temp.staged_observation", [], |row| {
            row.get(0)
        })?;
    let inserted: u64 = transaction.query_row(
        "SELECT count(*) FROM temp.staged_observation s LEFT JOIN observed_value o
         ON o.series_id=s.series_id AND o.observed_at=s.observed_at
         AND o.source_record_key=s.source_record_key WHERE o.series_id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let missing: u64 = transaction.query_row(
        "SELECT count(*) FROM temp.staged_observation WHERE value IS NULL",
        [],
        |row| row.get(0),
    )?;
    let updated = staged.saturating_sub(inserted);
    transaction.execute(
        "INSERT INTO observed_value(series_id, observed_at, source_record_key, source_time,
         time_basis, value, source_value, source_unit, quality_flags, import_request_id, imported_at)
         SELECT series_id, observed_at, source_record_key, source_time, time_basis, value,
         source_value, source_unit, quality_flags, request_id, imported_at
         FROM temp.staged_observation WHERE 1
         ON CONFLICT(series_id, observed_at, source_record_key) DO UPDATE SET
         source_time=excluded.source_time, time_basis=excluded.time_basis, value=excluded.value,
         source_value=excluded.source_value, source_unit=excluded.source_unit,
         quality_flags=excluded.quality_flags, import_request_id=excluded.import_request_id,
         imported_at=excluded.imported_at",
        [],
    )?;
    {
        let mut statement = transaction.prepare_cached(
            "INSERT INTO publication_coverage(manifest_id, series_id, first_observed_at,
             last_observed_at, source_rows) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for coverage in source_coverage {
            statement.execute(params![
                manifest_id,
                coverage.series_id,
                coverage.first_at,
                coverage.last_at,
                coverage.rows as i64
            ])?;
        }
    }
    {
        let mut statement = transaction.prepare_cached(
            "INSERT INTO sync_state(series_id, last_successful_start, last_successful_end, request_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(series_id) DO UPDATE SET
             last_successful_start=CASE WHEN excluded.last_successful_end >= sync_state.last_successful_end
                 THEN excluded.last_successful_start ELSE sync_state.last_successful_start END,
             last_successful_end=max(sync_state.last_successful_end, excluded.last_successful_end),
             request_id=CASE WHEN excluded.last_successful_end >= sync_state.last_successful_end
                 THEN excluded.request_id ELSE sync_state.request_id END",
        )?;
        for coverage in checked_coverage {
            statement.execute(params![
                coverage.series_id,
                coverage.requested_start,
                coverage.checked_through,
                request_id
            ])?;
        }
    }
    let mut result = counts.clone();
    result.inserted = inserted;
    result.updated = updated;
    result.missing = missing;
    let counts_json = serde_json::to_string(&result)?;
    transaction.execute(
        "UPDATE manifest SET status='completed', actual_start=?2, actual_end=?3,
         counts_json=?4, completed_at=?5, error=NULL WHERE manifest_id=?1",
        params![
            manifest_id,
            actual_start,
            actual_end,
            counts_json,
            now_text()
        ],
    )?;
    transaction.commit()?;
    Ok(result)
}

pub fn completed_manifest_count(connection: &Connection, request_id: &str) -> Result<u64> {
    Ok(connection.query_row(
        "SELECT count(*) FROM manifest WHERE request_id=?1 AND status='completed'",
        [request_id],
        |row| row.get(0),
    )?)
}

pub fn status(connection: &Connection) -> Result<()> {
    let counts: (i64, i64, i64, i64) = connection.query_row(
        "SELECT (SELECT count(*) FROM station), (SELECT count(*) FROM observed_series),
         (SELECT count(*) FROM observed_value), (SELECT count(*) FROM request)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    println!(
        "stations={} series={} observations={} requests={}",
        counts.0, counts.1, counts.2, counts.3
    );
    let mut requests = connection.prepare(
        "SELECT request_id, provider, mode, status, started_at, COALESCE(error, '')
         FROM request ORDER BY started_at DESC LIMIT 20",
    )?;
    let rows = requests.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    for row in rows {
        let (id, provider, mode, status, started, error) = row?;
        println!("{id} {provider} {mode} {status} {started} {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_database() -> std::path::PathBuf {
        let runs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "inmet-db-{}-{}.sqlite",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ))
    }

    fn request(connection: &Connection, start: &str) -> String {
        let id = request_id();
        create_request(
            connection,
            &id,
            "inmet",
            "automatic",
            "[\"A001\"]",
            "[\"all\"]",
            "historical",
            start,
            "2025-01-01",
        )
        .unwrap();
        id
    }

    #[test]
    fn refuses_to_open_the_reference_database() {
        let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join("scratch/history.sqlite");
        let error = open(&reference).unwrap_err().to_string();
        assert!(error.contains("refusing to modify the reference database"));
    }

    #[test]
    fn initializes_current_schema_repeatedly_and_stores_request_window() {
        let path = temporary_database();
        let connection = open(&path).unwrap();
        let reopened = open(&path).unwrap();
        let tables: i64 = reopened
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table'
                 AND name IN ('provider', 'station', 'variable', 'station_observed_variable',
                     'observed_series', 'request', 'http_attempt', 'manifest',
                     'publication_coverage', 'observed_value', 'sync_state')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 11);
        let id = request(&reopened, "2025-01-01");
        let days: Option<i64> = reopened
            .query_row(
                "SELECT request_window_days FROM request WHERE request_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(days, None);
        reopened
            .execute(
                "UPDATE request SET request_window_days=90 WHERE request_id=?1",
                [&id],
            )
            .unwrap();
        let days: Option<i64> = reopened
            .query_row(
                "SELECT request_window_days FROM request WHERE request_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(days, Some(90));
        assert!(
            reopened
                .execute(
                    "UPDATE request SET request_window_days=2 WHERE request_id=?1",
                    [&id],
                )
                .is_err()
        );
        let provider_type: String = reopened
            .query_row(
                "SELECT provider_type FROM provider WHERE provider_code='inmet'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(provider_type, "observation");
        drop(connection);
        drop(reopened);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
    }

    #[test]
    fn run_lock_serializes_writers_and_reconciles_abandoned_work() {
        let path = temporary_database();
        let lock = acquire_run_lock(&path).unwrap();
        assert!(acquire_run_lock(&path).is_err());
        let connection = open(&path).unwrap();
        let id = request(&connection, "2025-01-01");
        update_resolution(&connection, &id, "{}", "2025-01-01", "[]").unwrap();
        let manifest = create_manifest(
            &connection,
            &id,
            2025,
            "2025-01-01",
            "2025-01-01",
            "interrupted.zip.part",
        )
        .unwrap();
        let attempt = begin_attempt(
            &connection,
            &id,
            manifest,
            "https://portal.inmet.gov.br/uploads/dadoshistoricos/2025.zip",
            1,
            None,
        )
        .unwrap();
        drop(connection);
        drop(lock);

        let _next_lock = acquire_run_lock(&path).unwrap();
        let connection = open(&path).unwrap();
        reconcile_abandoned(&connection).unwrap();
        let request_status: String = connection
            .query_row(
                "SELECT status FROM request WHERE request_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(request_status, "interrupted");
        let attempt_state: (String, Option<String>) = connection
            .query_row(
                "SELECT error, completed_at FROM http_attempt WHERE attempt_id=?1",
                [attempt],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(attempt_state.0.contains("interrupted"));
        assert!(attempt_state.1.is_some());
        let manifest_state: String = connection
            .query_row(
                "SELECT status FROM manifest WHERE manifest_id=?1",
                [manifest],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(manifest_state, "failed");

        drop(connection);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
        let _ = std::fs::remove_file(run_lock_path(&path));
    }

    #[cfg(unix)]
    #[test]
    fn run_lock_uses_the_canonical_database_path_for_symlink_aliases() {
        let path = temporary_database();
        let alias = path.with_file_name(format!(
            "{}-alias.sqlite",
            path.file_stem().unwrap().to_string_lossy()
        ));
        let lock = acquire_run_lock(&path).unwrap();
        drop(open(&path).unwrap());
        std::os::unix::fs::symlink(&path, &alias).unwrap();

        assert!(acquire_run_lock(&alias).is_err());

        drop(lock);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&alias);
        let _ = std::fs::remove_file(run_lock_path(&path));
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
    }

    #[test]
    fn imports_upsert_revised_values_and_commit_checkpoints_with_provenance() {
        let path = temporary_database();
        let mut connection = open(&path).unwrap();
        let variables = [
            Variable {
                code: "v1",
                unit: "mm",
                interval: "hourly",
                statistic: "total",
                description: "test",
            },
            Variable {
                code: "v2",
                unit: "mm",
                interval: "hourly",
                statistic: "total",
                description: "test",
            },
        ];
        seed_variables(&connection, &variables).unwrap();
        let station = Station {
            code: "A001".to_owned(),
            name: Some("BRASILIA".to_owned()),
            municipality: None,
            region: None,
            uf: Some("DF".to_owned()),
            latitude: None,
            longitude: None,
            elevation_m: None,
            founded_on: None,
        };
        let station_id = store_station(&connection, &station).unwrap();
        let missing_name = Station {
            name: None,
            ..station.clone()
        };
        assert_eq!(
            store_station(&connection, &missing_name).unwrap(),
            station_id
        );
        let station_name: String = connection
            .query_row(
                "SELECT station_name FROM station WHERE station_id=?1",
                [station_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(station_name, "BRASILIA");
        let series_id = ensure_series(&connection, station_id, &variables[0]).unwrap();
        assert_eq!(
            ensure_series(&connection, station_id, &variables[0]).unwrap(),
            series_id
        );
        let other_dimensions = [
            ("another-product", "hourly", "total", "as_published", "UTC"),
            (PRODUCT, "daily", "total", "as_published", "UTC"),
            (PRODUCT, "hourly", "mean", "as_published", "UTC"),
            (PRODUCT, "hourly", "total", "1", "UTC"),
            (PRODUCT, "hourly", "total", "as_published", "local"),
        ];
        for (product, interval, statistic, consistency, time_basis) in other_dimensions {
            let other_id = ensure_series_for(
                &connection,
                station_id,
                product,
                variables[0].code,
                interval,
                statistic,
                consistency,
                time_basis,
            )
            .unwrap();
            assert_ne!(other_id, series_id);
        }
        connection
            .execute(
                "INSERT INTO observed_series(station_id, product, variable_code, interval,
                 statistic, consistency, time_basis, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'curated')",
                params![
                    station_id,
                    PRODUCT,
                    variables[0].code,
                    variables[0].interval,
                    variables[0].statistic,
                    "as_published",
                    "UTC"
                ],
            )
            .unwrap();
        assert_eq!(
            ensure_series(&connection, station_id, &variables[0]).unwrap(),
            series_id
        );
        let state: String = connection
            .query_row(
                "SELECT state FROM observed_series WHERE series_id=?1",
                [series_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "raw");
        ensure_series(&connection, station_id, &variables[1]).unwrap();
        let memberships: i64 = connection
            .query_row(
                "SELECT count(*) FROM station_observed_variable WHERE station_id=?1",
                [station_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(memberships, 2);
        let unnamed = Station {
            code: "A002".to_owned(),
            name: None,
            municipality: None,
            region: None,
            uf: None,
            latitude: None,
            longitude: None,
            elevation_m: None,
            founded_on: None,
        };
        let unnamed_id = store_station(&connection, &unnamed).unwrap();
        let fallback_name: String = connection
            .query_row(
                "SELECT station_name FROM station WHERE station_id=?1",
                [unnamed_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fallback_name, "A002");
        let first_request = request(&connection, "2025-01-01");
        let first_manifest = create_manifest(
            &connection,
            &first_request,
            2025,
            "2025-01-01",
            "2025-01-01",
            "fixture.zip",
        )
        .unwrap();
        clear_staging(&connection).unwrap();
        stage_batch(
            &mut connection,
            &[StagedObservation {
                series_id,
                observed_at: "2025-01-01T00:00:00Z".to_owned(),
                source_record_key: String::new(),
                source_time: "2025-01-01 0000 UTC".to_owned(),
                time_basis: "UTC".to_owned(),
                value: Some(0.0),
                source_value: "0".to_owned(),
                source_unit: "mm".to_owned(),
                quality_flags: "[]".to_owned(),
                request_id: first_request.clone(),
                imported_at: now_text(),
            }],
        )
        .unwrap();
        let coverage = [Coverage {
            series_id,
            first_at: "2025-01-01T00:00:00Z".to_owned(),
            last_at: "2025-01-01T00:00:00Z".to_owned(),
            rows: 1,
        }];
        let checked = [CheckedCoverage {
            series_id,
            requested_start: "2025-01-01".to_owned(),
            checked_through: "2025-01-01T00:00:00Z".to_owned(),
        }];
        let inserted = apply_staged_import(
            &mut connection,
            &first_request,
            first_manifest,
            &ImportCounts::default(),
            &coverage,
            &checked,
            Some("2025-01-01T00:00:00Z"),
            Some("2025-01-01T00:00:00Z"),
        )
        .unwrap();
        assert_eq!((inserted.inserted, inserted.updated), (1, 0));
        assert_eq!(
            latest_for_series(&connection, "A001", "v1")
                .unwrap()
                .as_deref(),
            Some("2025-01-01")
        );
        assert_eq!(latest_for_series(&connection, "A001", "v2").unwrap(), None);

        let second_request = request(&connection, "2025-01-01");
        let second_manifest = create_manifest(
            &connection,
            &second_request,
            2025,
            "2025-01-01",
            "2025-01-01",
            "fixture.zip",
        )
        .unwrap();
        clear_staging(&connection).unwrap();
        stage_batch(
            &mut connection,
            &[
                StagedObservation {
                    series_id,
                    observed_at: "2025-01-01T00:00:00Z".to_owned(),
                    source_record_key: String::new(),
                    source_time: "2025-01-01 0000 UTC".to_owned(),
                    time_basis: "UTC".to_owned(),
                    value: Some(0.4),
                    source_value: "0,4".to_owned(),
                    source_unit: "mm".to_owned(),
                    quality_flags: "[]".to_owned(),
                    request_id: second_request.clone(),
                    imported_at: now_text(),
                },
                StagedObservation {
                    series_id,
                    observed_at: "2025-01-01T00:00:00Z".to_owned(),
                    source_record_key: "sample=2".to_owned(),
                    source_time: "2025-01-01 0000 UTC duplicate".to_owned(),
                    time_basis: "UTC".to_owned(),
                    value: Some(0.5),
                    source_value: "0,5".to_owned(),
                    source_unit: "mm".to_owned(),
                    quality_flags: "[]".to_owned(),
                    request_id: second_request.clone(),
                    imported_at: now_text(),
                },
            ],
        )
        .unwrap();
        let revised = apply_staged_import(
            &mut connection,
            &second_request,
            second_manifest,
            &ImportCounts::default(),
            &coverage,
            &checked,
            Some("2025-01-01T00:00:00Z"),
            Some("2025-01-01T00:00:00Z"),
        )
        .unwrap();
        assert_eq!((revised.inserted, revised.updated), (1, 1));
        let (value, provenance, observations): (f64, String, i64) = connection
            .query_row(
                "SELECT value, import_request_id, (SELECT count(*) FROM observed_value)
             FROM observed_value WHERE series_id=?1 AND source_record_key=''",
                [series_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(value, 0.4);
        assert_eq!(provenance, second_request);
        assert_eq!(observations, 2);

        let failed_request = request(&connection, "2025-01-01");
        let failed_manifest = create_manifest(
            &connection,
            &failed_request,
            2025,
            "2025-01-01",
            "2025-01-01",
            "fixture.zip",
        )
        .unwrap();
        clear_staging(&connection).unwrap();
        stage_batch(
            &mut connection,
            &[StagedObservation {
                series_id,
                observed_at: "2025-01-02T00:00:00Z".to_owned(),
                source_record_key: String::new(),
                source_time: "2025-01-02 0000 UTC".to_owned(),
                time_basis: "UTC".to_owned(),
                value: Some(1.0),
                source_value: "1".to_owned(),
                source_unit: "mm".to_owned(),
                quality_flags: "[]".to_owned(),
                request_id: failed_request.clone(),
                imported_at: now_text(),
            }],
        )
        .unwrap();
        let invalid_coverage = [Coverage {
            series_id: i64::MAX,
            first_at: "2025-01-02T00:00:00Z".to_owned(),
            last_at: "2025-01-02T00:00:00Z".to_owned(),
            rows: 1,
        }];
        assert!(
            apply_staged_import(
                &mut connection,
                &failed_request,
                failed_manifest,
                &ImportCounts::default(),
                &invalid_coverage,
                &[],
                Some("2025-01-02T00:00:00Z"),
                Some("2025-01-02T00:00:00Z"),
            )
            .is_err()
        );
        let count: i64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let foreign_key_errors: i64 = connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(foreign_key_errors, 0);
        assert_eq!(
            latest_for_series(&connection, "A001", "v1")
                .unwrap()
                .as_deref(),
            Some("2025-01-01")
        );
        finish_request(
            &connection,
            &failed_request,
            "failed",
            None,
            Some("fixture failure"),
        )
        .unwrap();
        let status: String = connection
            .query_row(
                "SELECT status FROM request WHERE request_id=?1",
                [&failed_request],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "failed");

        drop(connection);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
    }
}

use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, FixedOffset, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

const DEFAULT_TIMEZONE: &str = "-03:00";
const VERSIONS: [&str; 3] = ["provider_raw", "provider_curated", "local_curated"];

pub struct RunLock {
    _file: File,
}

pub fn acquire_run_lock(database: &Path) -> Result<RunLock> {
    ensure_not_reference_database(database)?;
    let path = run_lock_path(&normalized_path(database)?);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening run lock {}", path.display()))?;
    file.try_lock().with_context(|| {
        format!(
            "another retrieval is already using this database (lock {})",
            path.display()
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
    pub station_number: String,
    pub variable: String,
    pub observed_at: String,
    pub version: String,
    pub value: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct CheckedCoverage {
    pub station_number: String,
    pub variable: String,
    pub start: String,
    pub end: String,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResumeInfo {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub expected_size: Option<u64>,
}

pub fn open(path: &Path) -> Result<Connection> {
    open_with_timezone(path, None)
}

pub fn open_with_timezone(path: &Path, requested_timezone: Option<&str>) -> Result<Connection> {
    ensure_not_reference_database(path)?;
    let requested_timezone = requested_timezone.map(validate_timezone).transpose()?;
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
    initialize_schema(&connection, requested_timezone.as_deref())?;
    Ok(connection)
}

fn ensure_not_reference_database(path: &Path) -> Result<()> {
    let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join("scratch/history.sqlite");
    if normalized_path(path)? == normalized_path(&reference)? {
        bail!(
            "refusing to modify the reference database {}; choose a fresh application database",
            path.display()
        );
    }
    Ok(())
}

fn normalized_path(path: &Path) -> Result<PathBuf> {
    if let Ok(path) = path.canonicalize() {
        return Ok(path);
    }
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let Some(parent) = absolute.parent() else {
        return Ok(absolute);
    };
    let Some(name) = absolute.file_name() else {
        return Ok(absolute);
    };
    Ok(parent
        .canonicalize()
        .map(|p| p.join(name))
        .unwrap_or(absolute))
}

fn initialize_schema(connection: &Connection, requested_timezone: Option<&str>) -> Result<()> {
    let existing: Vec<String> = {
        let mut statement = connection.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    if existing.iter().any(|name| {
        [
            "provider",
            "station",
            "variable",
            "observed_series",
            "observed_value",
            "request",
            "manifest",
        ]
        .contains(&name.as_str())
    }) {
        bail!(
            "database uses an incompatible schema; choose a fresh application database (automatic migration is not supported)"
        );
    }
    if existing.iter().any(|name| name == "station_variables") {
        let columns = {
            let mut statement = connection.prepare("PRAGMA table_info(station_variables)")?;
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !columns
            .iter()
            .any(|column| column == "measurement_definition")
        {
            bail!(
                "database uses an incompatible schema; choose a fresh application database (automatic migration is not supported)"
            );
        }
    }
    if existing.iter().any(|name| name == "variables") {
        let obsolete_variables: i64 = connection.query_row(
            "SELECT count(*) FROM variables WHERE variable IN (
                'rain_daily','level_daily','flow_daily','rain_hourly',
                'station_pressure_hourly','station_pressure_max_previous_hour','station_pressure_min_previous_hour',
                'global_radiation_hourly','air_temperature_hourly','dew_point_temperature_hourly',
                'air_temperature_max_previous_hour','air_temperature_min_previous_hour',
                'dew_point_max_previous_hour','dew_point_min_previous_hour',
                'relative_humidity_max_previous_hour','relative_humidity_min_previous_hour',
                'relative_humidity_hourly','wind_direction_hourly','wind_gust_max_hourly','wind_speed_hourly'
            )",
            [],
            |row| row.get(0),
        )?;
        ensure!(
            obsolete_variables == 0,
            "database contains retired variable codes; use a fresh database and re-import (automatic migration is not supported)"
        );
    }
    connection.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS stations (
             station_number TEXT PRIMARY KEY,
             provider TEXT NOT NULL,
             original_station_number TEXT NOT NULL,
             name TEXT,
             municipality TEXT,
             region TEXT,
             uf TEXT,
             latitude REAL,
             longitude REAL,
             elevation_m REAL,
             founded_on TEXT
         );
         CREATE TABLE IF NOT EXISTS variables (
             variable TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             unit TEXT NOT NULL,
             description TEXT
         );
         CREATE TABLE IF NOT EXISTS station_variables (
             station_number TEXT NOT NULL REFERENCES stations(station_number),
             variable TEXT NOT NULL REFERENCES variables(variable),
             interval TEXT NOT NULL,
             statistic TEXT NOT NULL,
             measurement_definition TEXT NOT NULL,
             PRIMARY KEY(station_number, variable)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS observed_value_versions (
             station_number TEXT NOT NULL,
             variable TEXT NOT NULL,
             observed_at TEXT NOT NULL,
             version TEXT NOT NULL CHECK(version IN ('provider_raw','provider_curated','local_curated')),
             value REAL,
             PRIMARY KEY(station_number, variable, observed_at, version),
             FOREIGN KEY(station_number, variable) REFERENCES station_variables(station_number, variable)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS retrieval_coverage (
             station_number TEXT NOT NULL,
             variable TEXT NOT NULL,
             start TEXT NOT NULL,
             end TEXT NOT NULL,
             retrieved_at TEXT NOT NULL,
             CHECK(start < end),
             FOREIGN KEY(station_number, variable) REFERENCES station_variables(station_number, variable)
         );
         CREATE INDEX IF NOT EXISTS retrieval_coverage_lookup ON retrieval_coverage(station_number, variable, start, end);
         CREATE TABLE IF NOT EXISTS database_config (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE VIEW IF NOT EXISTS observed_values AS
         SELECT station_number, variable, observed_at, value FROM (
             SELECT station_number, variable, observed_at, value,
                    row_number() OVER (PARTITION BY station_number, variable, observed_at
                                      ORDER BY CASE version WHEN 'local_curated' THEN 0
                                                            WHEN 'provider_curated' THEN 1 ELSE 2 END) AS rank
             FROM observed_value_versions
         ) WHERE rank=1;
         CREATE INDEX IF NOT EXISTS observed_values_time ON observed_value_versions(observed_at);
         COMMIT;"
    ).context("creating observed-data schema")?;
    let configured: Option<String> = connection
        .query_row(
            "SELECT value FROM database_config WHERE key='timezone'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match configured {
        Some(timezone) => {
            if let Some(requested) = requested_timezone {
                ensure!(
                    timezone == requested,
                    "database timezone is {timezone}; changing it requires converting existing observations and coverage"
                );
            }
        }
        None => {
            connection.execute(
                "INSERT INTO database_config(key,value) VALUES('timezone',?1)",
                [requested_timezone.unwrap_or(DEFAULT_TIMEZONE)],
            )?;
        }
    }
    Ok(())
}

pub fn validate_timezone(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    ensure!(
        bytes.len() == 6
            && matches!(bytes[0], b'+' | b'-')
            && bytes[3] == b':'
            && bytes[1..3]
                .iter()
                .chain(&bytes[4..6])
                .all(u8::is_ascii_digit),
        "timezone must be a fixed offset in ±HH:MM form"
    );
    let hour: i32 = value[1..3].parse()?;
    let minute: i32 = value[4..6].parse()?;
    ensure!(
        hour <= 14 && minute < 60 && (hour < 14 || minute == 0),
        "timezone offset must be between -14:00 and +14:00"
    );
    Ok(value.to_owned())
}

fn fixed_offset(value: &str) -> Result<FixedOffset> {
    let text = validate_timezone(value)?;
    let sign = if text.starts_with('-') { -1 } else { 1 };
    Ok(FixedOffset::east_opt(
        sign * (text[1..3].parse::<i32>()? * 3600 + text[4..6].parse::<i32>()? * 60),
    )
    .unwrap())
}

pub fn timezone(connection: &Connection) -> Result<String> {
    Ok(connection.query_row(
        "SELECT value FROM database_config WHERE key='timezone'",
        [],
        |r| r.get(0),
    )?)
}

pub fn today(connection: &Connection) -> Result<NaiveDate> {
    Ok(Utc::now()
        .with_timezone(&fixed_offset(&timezone(connection)?)?)
        .date_naive())
}

pub fn normalize_observed_at(
    connection: &Connection,
    value: &str,
    known_timezone: Option<&str>,
) -> Result<String> {
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(date.format("%Y-%m-%d").to_string());
    }
    let database_timezone = timezone(connection)?;
    let source = if let Ok(datetime) = DateTime::parse_from_rfc3339(value) {
        datetime
    } else if let Ok(datetime) = DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f%z") {
        datetime
    } else {
        let offset = fixed_offset(known_timezone.unwrap_or(&database_timezone))?;
        let naive = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M"))
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S"))
            .with_context(|| format!("invalid observation timestamp {value:?}"))?;
        offset
            .from_local_datetime(&naive)
            .single()
            .context("timestamp is ambiguous in fixed timezone")?
    };
    let target = fixed_offset(&database_timezone)?;
    Ok(source
        .with_timezone(&target)
        .to_rfc3339_opts(SecondsFormat::Nanos, false))
}

pub fn midnight_boundary(connection: &Connection, date: NaiveDate) -> Result<String> {
    let offset = fixed_offset(&timezone(connection)?)?;
    Ok(offset
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Nanos, false))
}

pub fn request_id() -> String {
    format!(
        "{}-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or_default(),
        std::process::id()
    )
}
pub fn now_text() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn readable_name(code: &str) -> String {
    match code {
        "rain" => "Precipitation".to_owned(),
        "level" => "Water level".to_owned(),
        "flow" => "Discharge".to_owned(),
        _ => code
            .split('_')
            .map(|part| {
                let mut c = part.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub fn seed_variables(connection: &Connection, variables: &[Variable]) -> Result<()> {
    for variable in variables {
        seed_variable(
            connection,
            variable.code,
            variable.unit,
            variable.description,
        )?;
    }
    Ok(())
}

pub fn seed_variable(
    connection: &Connection,
    code: &str,
    unit: &str,
    description: &str,
) -> Result<()> {
    connection.execute("INSERT INTO variables(variable,name,unit,description) VALUES(?1,?2,?3,?4) ON CONFLICT(variable) DO NOTHING", params![code, readable_name(code), unit, description])?;
    let stored: (String, String) = connection.query_row(
        "SELECT unit,description FROM variables WHERE variable=?1",
        [code],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        stored == (unit.to_owned(), description.to_owned()),
        "metadata for variable {code} changed; refusing to merge distinct meanings"
    );
    Ok(())
}

pub fn store_station(connection: &Connection, station: &Station) -> Result<String> {
    store_station_for(connection, "inmet", "automatic", "", station)
}

pub fn store_station_for(
    connection: &Connection,
    provider: &str,
    _station_type: &str,
    _product: &str,
    station: &Station,
) -> Result<String> {
    let station_number = format!("{}:{}", provider.to_ascii_lowercase(), station.code);
    connection.execute(
        "INSERT INTO stations(station_number,provider,original_station_number,name,municipality,region,uf,latitude,longitude,elevation_m,founded_on)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(station_number) DO UPDATE SET
           name=COALESCE(NULLIF(excluded.name,''),stations.name), municipality=COALESCE(excluded.municipality,stations.municipality),
           region=COALESCE(excluded.region,stations.region), uf=COALESCE(excluded.uf,stations.uf),
           latitude=COALESCE(excluded.latitude,stations.latitude), longitude=COALESCE(excluded.longitude,stations.longitude),
           elevation_m=COALESCE(excluded.elevation_m,stations.elevation_m), founded_on=COALESCE(excluded.founded_on,stations.founded_on)",
        params![station_number, provider.to_ascii_lowercase(), station.code, station.name, station.municipality, station.region, station.uf, station.latitude, station.longitude, station.elevation_m, station.founded_on],
    )?;
    Ok(station_number)
}

pub fn known_station_codes(connection: &Connection) -> Result<Vec<String>> {
    let mut statement = connection.prepare("SELECT original_station_number FROM stations WHERE provider='inmet' ORDER BY original_station_number")?;
    Ok(statement
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn ensure_station_variable(
    connection: &Connection,
    station_number: &str,
    variable: &str,
    interval: &str,
    statistic: &str,
) -> Result<()> {
    ensure_station_variable_with_definition(
        connection,
        station_number,
        variable,
        interval,
        statistic,
        "",
    )
}

pub fn ensure_station_variable_with_definition(
    connection: &Connection,
    station_number: &str,
    variable: &str,
    interval: &str,
    statistic: &str,
    measurement_definition: &str,
) -> Result<()> {
    connection.execute("INSERT INTO station_variables(station_number,variable,interval,statistic,measurement_definition) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(station_number,variable) DO NOTHING", params![station_number,variable,interval,statistic,measurement_definition])?;
    let stored: (String, String, String) = connection.query_row(
        "SELECT interval,statistic,measurement_definition FROM station_variables WHERE station_number=?1 AND variable=?2",
        params![station_number, variable],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        stored.0 == interval,
        "station {station_number}/{variable} is already registered with interval {}; source definition {interval}/{statistic}/{measurement_definition} is incompatible",
        stored.0
    );
    if statistic == "as_published" && measurement_definition.is_empty() {
        return Ok(());
    }
    if stored.1 == "as_published" && stored.2.is_empty() {
        connection.execute(
            "UPDATE station_variables SET statistic=?3,measurement_definition=?4 WHERE station_number=?1 AND variable=?2",
            params![station_number, variable, statistic, measurement_definition],
        )?;
        return Ok(());
    }
    ensure!(
        stored.1 == statistic
            && (stored.2.is_empty()
                || measurement_definition.is_empty()
                || stored.2 == measurement_definition),
        "station {station_number}/{variable} is already registered as {}/{}/{}; source definition {interval}/{statistic}/{measurement_definition} is incompatible",
        stored.0,
        stored.1,
        stored.2
    );
    if stored.2.is_empty() && !measurement_definition.is_empty() {
        connection.execute(
            "UPDATE station_variables SET measurement_definition=?3 WHERE station_number=?1 AND variable=?2",
            params![station_number, variable, measurement_definition],
        )?;
    }
    Ok(())
}

pub fn latest_coverage_end(
    connection: &Connection,
    station_number: &str,
    variable: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT max(end) FROM retrieval_coverage WHERE station_number=?1 AND variable=?2",
            params![station_number, variable],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

pub fn uncovered_periods(
    connection: &Connection,
    station_number: &str,
    variable: &str,
    start: &str,
    end: &str,
    refresh: bool,
) -> Result<Vec<(String, String)>> {
    ensure!(start < end, "retrieval scope must have start before end");
    if refresh {
        return Ok(vec![(start.to_owned(), end.to_owned())]);
    }
    let mut statement = connection.prepare("SELECT start,end FROM retrieval_coverage WHERE station_number=?1 AND variable=?2 AND end>?3 AND start<?4 ORDER BY start")?;
    let covered = statement
        .query_map(params![station_number, variable, start, end], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut gaps = Vec::new();
    let mut cursor = start.to_owned();
    for (covered_start, covered_end) in covered {
        if covered_start > cursor {
            gaps.push((cursor.clone(), covered_start.min(end.to_owned())));
        }
        if covered_end > cursor {
            cursor = covered_end;
        }
        if cursor.as_str() >= end {
            break;
        }
    }
    if cursor.as_str() < end {
        gaps.push((cursor, end.to_owned()));
    }
    Ok(gaps.into_iter().filter(|(a, b)| a < b).collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ValidatorSidecar {
    resume: ResumeInfo,
}
fn sidecar(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".validators.json");
    PathBuf::from(name)
}
pub fn read_resume_info(path: &Path) -> Result<Option<ResumeInfo>> {
    let sidecar = sidecar(path);
    if !sidecar.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&sidecar)
        .with_context(|| format!("reading download validator sidecar {}", sidecar.display()))?;
    Ok(Some(
        serde_json::from_slice::<ValidatorSidecar>(&bytes)?.resume,
    ))
}
pub fn write_resume_info(path: &Path, info: &ResumeInfo) -> Result<()> {
    let path = sidecar(path);
    std::fs::write(
        &path,
        serde_json::to_vec(&ValidatorSidecar {
            resume: info.clone(),
        })?,
    )
    .with_context(|| format!("writing download validator sidecar {}", path.display()))?;
    Ok(())
}

pub fn clear_staging(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS staged_observation (
        station_number TEXT NOT NULL, variable TEXT NOT NULL, observed_at TEXT NOT NULL,
        version TEXT NOT NULL CHECK(version IN ('provider_raw','provider_curated','local_curated')),
        value REAL, PRIMARY KEY(station_number,variable,observed_at,version)
    ) WITHOUT ROWID; DELETE FROM temp.staged_observation;",
    )?;
    Ok(())
}

pub fn stage_batch(connection: &mut Connection, rows: &[StagedObservation]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = connection.transaction()?;
    {
        let mut find = tx.prepare_cached("SELECT value FROM temp.staged_observation WHERE station_number=?1 AND variable=?2 AND observed_at=?3 AND version=?4")?;
        let mut insert = tx.prepare_cached("INSERT INTO temp.staged_observation(station_number,variable,observed_at,version,value) VALUES(?1,?2,?3,?4,?5)")?;
        for row in rows {
            ensure!(
                VERSIONS.contains(&row.version.as_str()),
                "invalid observation version {}",
                row.version
            );
            let old: Option<Option<f64>> = find
                .query_row(
                    params![
                        row.station_number,
                        row.variable,
                        row.observed_at,
                        row.version
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(old) = old {
                ensure!(
                    old == row.value,
                    "conflicting duplicate source rows for {}/{}/{} ({})",
                    row.station_number,
                    row.variable,
                    row.observed_at,
                    row.version
                );
            } else {
                insert.execute(params![
                    row.station_number,
                    row.variable,
                    row.observed_at,
                    row.version,
                    row.value
                ])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn apply_staged_import(
    connection: &mut Connection,
    counts: &ImportCounts,
    checked_coverage: &[CheckedCoverage],
) -> Result<ImportCounts> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let staged: u64 = tx.query_row("SELECT count(*) FROM temp.staged_observation", [], |r| {
        r.get(0)
    })?;
    let inserted: u64 = tx.query_row("SELECT count(*) FROM temp.staged_observation s LEFT JOIN observed_value_versions o USING(station_number,variable,observed_at,version) WHERE o.value IS NULL AND NOT EXISTS (SELECT 1 FROM observed_value_versions x WHERE x.station_number=s.station_number AND x.variable=s.variable AND x.observed_at=s.observed_at AND x.version=s.version)", [], |r| r.get(0))?;
    let missing: u64 = tx.query_row(
        "SELECT count(*) FROM temp.staged_observation WHERE value IS NULL",
        [],
        |r| r.get(0),
    )?;
    tx.execute("INSERT INTO observed_value_versions(station_number,variable,observed_at,version,value)
                SELECT station_number,variable,observed_at,version,value FROM temp.staged_observation WHERE 1
                ON CONFLICT(station_number,variable,observed_at,version) DO UPDATE SET value=excluded.value", [])?;
    let retrieved_at = now_text();
    for coverage in checked_coverage {
        merge_coverage(
            &tx,
            &coverage.station_number,
            &coverage.variable,
            &coverage.start,
            &coverage.end,
            &retrieved_at,
        )?;
    }
    let result = ImportCounts {
        inserted,
        updated: staged.saturating_sub(inserted),
        missing,
        ..counts.clone()
    };
    tx.commit()?;
    Ok(result)
}

fn merge_coverage(
    tx: &rusqlite::Transaction<'_>,
    station: &str,
    variable: &str,
    start: &str,
    end: &str,
    retrieved: &str,
) -> Result<()> {
    ensure!(start < end, "coverage period must be nonempty");
    let mut statement = tx.prepare("SELECT rowid,start,end,retrieved_at FROM retrieval_coverage WHERE station_number=?1 AND variable=?2 AND end>=?3 AND start<=?4")?;
    let entries = statement
        .query_map(params![station, variable, start, end], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut merged_start = start.to_owned();
    let mut merged_end = end.to_owned();
    let mut latest = retrieved.to_owned();
    for (id, old_start, old_end, old_retrieved) in entries {
        merged_start = merged_start.min(old_start);
        merged_end = merged_end.max(old_end);
        latest = latest.max(old_retrieved);
        tx.execute("DELETE FROM retrieval_coverage WHERE rowid=?1", [id])?;
    }
    tx.execute("INSERT INTO retrieval_coverage(station_number,variable,start,end,retrieved_at) VALUES(?1,?2,?3,?4,?5)",params![station,variable,merged_start,merged_end,latest])?;
    Ok(())
}

pub fn status(connection: &Connection) -> Result<()> {
    let counts: (i64,i64,i64,i64,i64,String) = connection.query_row(
        "SELECT (SELECT count(*) FROM stations),(SELECT count(*) FROM station_variables),
         (SELECT count(*) FROM observed_values),(SELECT count(*) FROM observed_value_versions),
         (SELECT count(*) FROM retrieval_coverage),(SELECT value FROM database_config WHERE key='timezone')",[],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
    println!(
        "stations={} station_variables={} preferred_values={} versions={} coverage={} timezone={}",
        counts.0, counts.1, counts.2, counts.3, counts.4, counts.5
    );
    Ok(())
}

pub fn remove_resume_sidecar(path: &Path) -> Result<()> {
    let path = sidecar(path);
    if path.exists() {
        std::fs::remove_file(&path)
            .with_context(|| format!("removing validator sidecar {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path() -> PathBuf {
        let runs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "contract-{}-{}.sqlite",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ))
    }

    fn pair(c: &Connection) -> String {
        let s = Station {
            code: "001".into(),
            name: Some("Station".into()),
            municipality: None,
            region: None,
            uf: None,
            latitude: None,
            longitude: None,
            elevation_m: None,
            founded_on: None,
        };
        let n = store_station_for(c, "ana", "conventional", "", &s).unwrap();
        seed_variable(c, "rain", "mm", "Precipitation").unwrap();
        ensure_station_variable(c, &n, "rain", "daily", "total").unwrap();
        assert_eq!(n, "ana:001");
        n
    }

    fn coverage(station: &str, start: &str, end: &str) -> CheckedCoverage {
        CheckedCoverage {
            station_number: station.into(),
            variable: "rain".into(),
            start: start.into(),
            end: end.into(),
        }
    }

    #[test]
    fn refuses_reference_and_rejects_old_schema() {
        let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join("scratch/history.sqlite");
        assert!(
            open(&reference)
                .unwrap_err()
                .to_string()
                .contains("refusing to modify")
        );
        let p = path();
        let c = Connection::open(&p).unwrap();
        c.execute_batch("CREATE TABLE observed_series(series_id INTEGER)")
            .unwrap();
        drop(c);
        assert!(
            open(&p)
                .unwrap_err()
                .to_string()
                .contains("incompatible schema")
        );
    }

    #[test]
    fn rejects_database_with_retired_cadence_suffixed_codes() {
        let p = path();
        let c = Connection::open(&p).unwrap();
        c.execute_batch("CREATE TABLE variables(variable TEXT PRIMARY KEY); INSERT INTO variables VALUES('rain_hourly');")
            .unwrap();
        drop(c);
        assert!(
            open(&p)
                .unwrap_err()
                .to_string()
                .contains("fresh database and re-import")
        );
    }

    #[test]
    fn view_prefers_curated_presence_even_when_null() {
        let c = open(&path()).unwrap();
        let s = pair(&c);
        for (version, value) in [
            ("provider_raw", Some(120.)),
            ("provider_curated", Some(125.)),
            ("local_curated", Some(123.)),
        ] {
            c.execute(
                "INSERT INTO observed_value_versions VALUES(?1,'rain','2020-01-01',?2,?3)",
                params![s, version, value],
            )
            .unwrap();
        }
        let get = || {
            c.query_row("SELECT value FROM observed_values", [], |r| {
                r.get::<_, Option<f64>>(0)
            })
            .unwrap()
        };
        assert_eq!(get(), Some(123.));
        c.execute(
            "UPDATE observed_value_versions SET value=NULL WHERE version='local_curated'",
            [],
        )
        .unwrap();
        assert_eq!(get(), None);
        c.execute(
            "DELETE FROM observed_value_versions WHERE version='local_curated'",
            [],
        )
        .unwrap();
        assert_eq!(get(), Some(125.));
    }

    #[test]
    fn imports_update_versions_preserve_local_values_and_merge_adjacent_coverage() {
        let mut c = open(&path()).unwrap();
        let s = pair(&c);
        let raw = StagedObservation {
            station_number: s.clone(),
            variable: "rain".into(),
            observed_at: "2020-01-01".into(),
            version: "provider_raw".into(),
            value: Some(1.),
        };
        let scope = coverage(
            &s,
            "2020-01-01T00:00:00.000000000-03:00",
            "2020-01-03T00:00:00.000000000-03:00",
        );
        clear_staging(&c).unwrap();
        stage_batch(&mut c, std::slice::from_ref(&raw)).unwrap();
        assert_eq!(
            apply_staged_import(&mut c, &ImportCounts::default(), &[scope])
                .unwrap()
                .inserted,
            1
        );
        c.execute(
            "INSERT INTO observed_value_versions VALUES(?1,'rain','2020-01-01','local_curated',9)",
            [&s],
        )
        .unwrap();
        clear_staging(&c).unwrap();
        stage_batch(
            &mut c,
            &[StagedObservation {
                value: Some(2.),
                ..raw.clone()
            }],
        )
        .unwrap();
        let next = coverage(
            &s,
            "2020-01-03T00:00:00.000000000-03:00",
            "2020-01-04T00:00:00.000000000-03:00",
        );
        assert_eq!(
            apply_staged_import(&mut c, &ImportCounts::default(), &[next])
                .unwrap()
                .updated,
            1
        );
        let preferred: Option<f64> = c
            .query_row("SELECT value FROM observed_values", [], |r| r.get(0))
            .unwrap();
        assert_eq!(preferred, Some(9.));
        let coverage_count: i64 = c
            .query_row("SELECT count(*) FROM retrieval_coverage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(coverage_count, 1);
        let end = "2020-01-04T00:00:00.000000000-03:00";
        assert!(
            uncovered_periods(
                &c,
                &s,
                "rain",
                "2020-01-01T00:00:00.000000000-03:00",
                end,
                false
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            uncovered_periods(
                &c,
                &s,
                "rain",
                "2020-01-01T00:00:00.000000000-03:00",
                end,
                true
            )
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn failed_foreign_key_commit_rolls_back_values_and_no_data_coverage_can_commit() {
        let mut c = open(&path()).unwrap();
        let s = pair(&c);
        clear_staging(&c).unwrap();
        stage_batch(
            &mut c,
            &[StagedObservation {
                station_number: s.clone(),
                variable: "rain".into(),
                observed_at: "2020-01-01".into(),
                version: "provider_raw".into(),
                value: Some(1.),
            }],
        )
        .unwrap();
        assert!(
            apply_staged_import(
                &mut c,
                &ImportCounts::default(),
                &[coverage(
                    "inmet:A001",
                    "2020-01-01T00:00:00.000000000-03:00",
                    "2020-01-02T00:00:00.000000000-03:00"
                )]
            )
            .is_err()
        );
        let values: i64 = c
            .query_row("SELECT count(*) FROM observed_value_versions", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(values, 0);
        clear_staging(&c).unwrap();
        apply_staged_import(
            &mut c,
            &ImportCounts::default(),
            &[coverage(
                &s,
                "2020-01-01T00:00:00.000000000-03:00",
                "2020-01-02T00:00:00.000000000-03:00",
            )],
        )
        .unwrap();
        assert_eq!(
            latest_coverage_end(&c, &s, "rain").unwrap().as_deref(),
            Some("2020-01-02T00:00:00.000000000-03:00")
        );
    }

    #[test]
    fn station_meaning_and_fixed_timezone_are_checked_without_losing_precision() {
        let p = path();
        let c = open_with_timezone(&p, Some("+02:00")).unwrap();
        let s = pair(&c);
        assert!(ensure_station_variable(&c, &s, "rain", "hourly", "instant").is_err());
        ensure_station_variable_with_definition(
            &c,
            &s,
            "rain",
            "daily",
            "total",
            "measurement-type=automatic",
        )
        .unwrap();
        assert!(
            ensure_station_variable_with_definition(
                &c,
                &s,
                "rain",
                "daily",
                "total",
                "measurement-type=manual",
            )
            .is_err()
        );
        assert!(open_with_timezone(&p, Some("-03:00")).is_err());
        let nanos = "2020-01-01T14:00:00.123456789+02:00";
        assert_eq!(
            normalize_observed_at(&c, "2020-01-01T12:00:00.123456789Z", None).unwrap(),
            nanos
        );
        assert_eq!(normalize_observed_at(&c, nanos, None).unwrap(), nanos);
        assert_eq!(
            normalize_observed_at(&c, "2020-01-01", None).unwrap(),
            "2020-01-01"
        );
    }

    #[test]
    fn canonical_catalog_is_shared_but_intervals_and_coverage_are_station_specific() {
        let c = open(&path()).unwrap();
        seed_variable(&c, "rain", "mm", "Precipitation").unwrap();
        seed_variable(&c, "level", "cm", "Water level").unwrap();
        seed_variable(&c, "flow", "m3/s", "Discharge").unwrap();
        seed_variables(&c, &crate::adapters::inmet_automatic_archives::VARIABLES).unwrap();

        let station = |code: &str| Station {
            code: code.to_owned(),
            name: None,
            municipality: None,
            region: None,
            uf: None,
            latitude: None,
            longitude: None,
            elevation_m: None,
            founded_on: None,
        };
        let ana = store_station_for(&c, "ana", "conventional", "", &station("001")).unwrap();
        let inmet = store_station(&c, &station("A001")).unwrap();
        ensure_station_variable(&c, &ana, "rain", "daily", "total").unwrap();
        ensure_station_variable(&c, &inmet, "rain", "hourly", "total").unwrap();

        let start = "2020-01-01T00:00:00.000000000-03:00";
        let end = "2020-01-02T00:00:00.000000000-03:00";
        c.execute(
            "INSERT INTO retrieval_coverage(station_number,variable,start,end,retrieved_at) VALUES(?1,'rain',?2,?3,?4)",
            rusqlite::params![inmet, start, end, now_text()],
        )
        .unwrap();

        assert!(ensure_station_variable(&c, &inmet, "rain", "daily", "total").is_err());
        let intervals: Vec<(String, String)> = c
            .prepare("SELECT station_number,interval FROM station_variables WHERE variable='rain' ORDER BY station_number")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            intervals,
            vec![
                ("ana:001".into(), "daily".into()),
                ("inmet:A001".into(), "hourly".into())
            ]
        );
        assert!(
            uncovered_periods(&c, &inmet, "rain", start, end, false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            uncovered_periods(&c, &ana, "rain", start, end, false)
                .unwrap()
                .len(),
            1
        );

        let catalog: (String, String, String) = c
            .query_row(
                "SELECT name,unit,description FROM variables WHERE variable='rain'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            catalog,
            ("Precipitation".into(), "mm".into(), "Precipitation".into())
        );
    }

    #[test]
    fn unresolved_no_data_definition_is_resolved_when_measurements_arrive() {
        let p = path();
        let c = open(&p).unwrap();
        seed_variable(&c, "level", "cm", "Water level").unwrap();
        let station = store_station_for(
            &c,
            "ana",
            "conventional",
            "",
            &Station {
                code: "002".into(),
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
        ensure_station_variable_with_definition(&c, &station, "level", "daily", "as_published", "")
            .unwrap();
        ensure_station_variable_with_definition(
            &c,
            &station,
            "level",
            "daily",
            "daily_mean",
            "source_code=ana_stage_type1_md1_hnone_daily",
        )
        .unwrap();
        let meaning: (String, String) = c
            .query_row(
                "SELECT statistic,measurement_definition FROM station_variables WHERE station_number=?1 AND variable='level'",
                [&station],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            meaning,
            (
                "daily_mean".into(),
                "source_code=ana_stage_type1_md1_hnone_daily".into()
            )
        );
        drop(c);
        let _ = std::fs::remove_file(p);
    }
}

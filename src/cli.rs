use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate, Utc};
use clap::{Args, Parser, Subcommand};
use rusqlite::Connection;
use serde::Serialize;

use crate::{ana, db, inmet};

#[derive(Parser)]
#[command(
    name = "inmet-observations",
    version,
    about = "Retrieve ANA conventional and INMET automatic observations into SQLite"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Fetch(FetchArgs),
    Status(StatusArgs),
}

#[derive(Args)]
struct FetchArgs {
    #[arg(long)]
    provider: String,
    #[arg(long = "station-type")]
    station_type: String,
    #[arg(long)]
    stations: String,
    #[arg(long)]
    mode: String,
    #[arg(long)]
    start: String,
    #[arg(long)]
    end: String,
    #[arg(long)]
    variables: String,
    #[arg(long, default_value = "observations.sqlite")]
    db: PathBuf,
}

#[derive(Args)]
struct StatusArgs {
    #[arg(long, default_value = "observations.sqlite")]
    db: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
struct RunResults {
    request_id: String,
    mode: String,
    end: String,
    years: Vec<i32>,
    artifacts: Vec<String>,
    stations: usize,
    variables: Vec<String>,
    counts: db::ImportCounts,
    warnings: Vec<String>,
    failures: Vec<String>,
}

#[derive(Clone, Copy)]
enum StartSpec {
    Latest,
    Date(NaiveDate),
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Fetch(args) => run_fetch(args),
        Command::Status(args) => {
            ensure!(
                args.db.exists(),
                "database {} does not exist",
                args.db.display()
            );
            let connection = db::open(&args.db)?;
            db::status(&connection)
        }
    }
}

fn run_fetch(args: FetchArgs) -> Result<()> {
    let _run_lock = db::acquire_run_lock(&args.db)?;
    let mut connection = db::open(&args.db)?;
    db::reconcile_abandoned(&connection)?;
    let request_id = db::request_id();
    db::create_request(
        &connection,
        &request_id,
        &args.provider,
        &args.station_type,
        &serde_json::json!({"requested": args.stations.as_str()}).to_string(),
        &serde_json::json!({"requested": args.variables.as_str()}).to_string(),
        &args.mode,
        &args.start,
        &args.end,
    )?;

    let result = run_fetch_inner(&args, &mut connection, &request_id);
    match result {
        Ok(results) => {
            let status = if results.failures.is_empty() {
                "completed"
            } else if results.stations > 0 {
                "partial"
            } else {
                "failed"
            };
            let failure_summary =
                (!results.failures.is_empty()).then(|| results.failures.join("; "));
            db::finish_request(
                &connection,
                &request_id,
                status,
                Some(&serde_json::to_string(&results)?),
                failure_summary.as_deref(),
            )?;
            println!("request={} status={status}", request_id);
            let source_scope = if results.artifacts.is_empty() {
                format!("years={}", join_years(&results.years))
            } else {
                format!("artifacts={}", results.artifacts.join(","))
            };
            println!(
                "{} stations={} variables={} parsed_rows={} inserted={} updated={} missing={} bytes={}",
                source_scope,
                results.stations,
                results.variables.len(),
                results.counts.parsed_rows,
                results.counts.inserted,
                results.counts.updated,
                results.counts.missing,
                results.counts.fetched_bytes
            );
            for warning in &results.warnings {
                eprintln!("warning: {warning}");
            }
            for failure in &results.failures {
                eprintln!("failed: {failure}");
            }
            if !results.failures.is_empty() {
                let description = if status == "partial" {
                    "partially completed"
                } else {
                    "failed"
                };
                bail!(
                    "retrieval {description}: {} station(s) failed; see the request result above",
                    results.failures.len()
                );
            }
            Ok(())
        }
        Err(error) => {
            let status = if db::completed_manifest_count(&connection, &request_id)? > 0 {
                "partial"
            } else {
                "failed"
            };
            db::finish_request(
                &connection,
                &request_id,
                status,
                None,
                Some(&format!("{error:#}")),
            )?;
            Err(error)
        }
    }
}

fn run_fetch_inner(
    args: &FetchArgs,
    connection: &mut Connection,
    request_id: &str,
) -> Result<RunResults> {
    if args.provider.eq_ignore_ascii_case("ana") {
        ensure!(
            args.station_type.eq_ignore_ascii_case("conventional"),
            "ANA supports --station-type conventional"
        );
        let imported = ana::run_fetch(
            connection,
            request_id,
            &args.stations,
            &args.mode,
            &args.start,
            &args.end,
            &args.variables,
            &download_directory(&args.db),
        )?;
        return Ok(RunResults {
            request_id: request_id.to_owned(),
            mode: args.mode.to_ascii_lowercase(),
            end: imported.end,
            years: Vec::new(),
            artifacts: imported.artifacts,
            stations: imported.stations,
            variables: imported.variables,
            counts: imported.counts,
            warnings: imported.warnings,
            failures: imported.failures,
        });
    }
    ensure!(
        args.provider.eq_ignore_ascii_case("inmet"),
        "provider {:?} is not implemented; this build supports ANA conventional CSV archives and INMET automatic archives",
        args.provider
    );
    ensure!(
        args.station_type.eq_ignore_ascii_case("automatic"),
        "station type {:?} is not implemented; use --station-type automatic",
        args.station_type
    );
    let mode = args.mode.to_ascii_lowercase();
    ensure!(
        mode == "historical" || mode == "incremental",
        "--mode must be historical or incremental"
    );
    let selected_stations = parse_stations(&args.stations)?;
    let selected_variables = parse_variables(&args.variables)?;
    db::seed_variables(connection, &inmet::VARIABLES)?;

    let today = Utc::now().date_naive();
    let start_spec = parse_start(&args.start)?;
    let end = resolve_end(&args.end, today)?;
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current UTC date {today}"
    );

    let mut limiter = inmet::RateLimiter::default();
    let http = inmet::client()?;
    let downloads_dir = download_directory(&args.db);
    let mut preloaded = None;
    let mut station_codes = selected_stations
        .as_ref()
        .map(|values| values.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    if matches!(start_spec, StartSpec::Latest) && selected_stations.is_none() {
        let year = today.year();
        let catalog = inmet::download_archive(
            connection,
            &http,
            &mut limiter,
            request_id,
            year,
            &format!("{year}-01-01"),
            &today.format("%Y-%m-%d").to_string(),
            &downloads_dir,
        )?;
        if let Err(error) = inmet::scan_archive_stations(&catalog.path, connection) {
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
                    inmet::VARIABLES[*variable_index].code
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
        .map(|index| inmet::VARIABLES[*index].code.to_owned())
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
            inmet::download_archive(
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
        let parsed = match inmet::parse_archive(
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

    Ok(RunResults {
        request_id: request_id.to_owned(),
        mode,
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
            let variable = &inmet::VARIABLES[*variable_index];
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
        return Ok((0..inmet::VARIABLES.len()).collect());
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
        let index = inmet::VARIABLES.iter().position(|variable| variable.code.eq_ignore_ascii_case(name))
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

fn download_directory(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(".downloads");
    PathBuf::from(name)
}

fn add_counts(total: &mut db::ImportCounts, next: &db::ImportCounts) {
    total.parsed_rows += next.parsed_rows;
    total.inserted += next.inserted;
    total.updated += next.updated;
    total.missing += next.missing;
    total.rejected += next.rejected;
    total.fetched_bytes += next.fetched_bytes;
}

fn join_years(years: &[i32]) -> String {
    years
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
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
        db::seed_variables(&connection, &inmet::VARIABLES).unwrap();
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
        let a001 = db::ensure_series(&connection, station("A001"), &inmet::VARIABLES[0]).unwrap();
        db::ensure_series(&connection, station("A002"), &inmet::VARIABLES[0]).unwrap();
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
            a001_start.get(&("A001".to_owned(), inmet::VARIABLES[0].code.to_owned())),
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

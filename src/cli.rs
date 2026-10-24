use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use rusqlite::Connection;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{adapters, db};

#[derive(Parser)]
#[command(
    name = "inmet-observations",
    version,
    about = "Retrieve ANA conventional, ANA telemetry, and INMET automatic observations into SQLite"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Fetch(Box<FetchArgs>),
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
    #[arg(
        long,
        help = "Re-read the requested period even when successful coverage exists"
    )]
    refresh: bool,
    #[arg(long, allow_hyphen_values = true, value_parser = db::validate_timezone, help = "Fixed database time offset (for example -03:00); choose on database creation")]
    timezone: Option<String>,
    #[arg(
        long,
        help = "Maximum elapsed ANA telemetry request-window days, including one-day padding at each end (default: 3650; telemetry only)"
    )]
    request_window_days: Option<u64>,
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

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Fetch(args) => run_fetch(*args),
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
    let telemetry_request_window_days = effective_telemetry_request_window_days(&args)?;
    let _run_lock = db::acquire_run_lock(&args.db)?;
    let mut connection = db::open_with_timezone(&args.db, args.timezone.as_deref())?;
    let request_id = db::request_id();

    let result = run_fetch_inner(
        &args,
        &mut connection,
        &request_id,
        telemetry_request_window_days,
    );
    match result {
        Ok(results) => {
            let status = if results.failures.is_empty() {
                "completed"
            } else if results.stations > 0 {
                "partial"
            } else {
                "failed"
            };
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
        Err(error) => Err(error),
    }
}

fn run_fetch_inner(
    args: &FetchArgs,
    connection: &mut Connection,
    request_id: &str,
    telemetry_request_window_days: Option<u64>,
) -> Result<RunResults> {
    let imported = if args.provider.eq_ignore_ascii_case("ana") {
        if args.station_type.eq_ignore_ascii_case("conventional") {
            let downloads_dir = download_directory(&args.db)?;
            adapters::ana_hidroweb_conventional::run_fetch(
                connection,
                request_id,
                &args.stations,
                &args.mode,
                &args.start,
                &args.end,
                &args.variables,
                &downloads_dir,
                args.refresh,
            )?
        } else {
            ensure!(
                args.station_type.eq_ignore_ascii_case("telemetry"),
                "ANA supports --station-type conventional or telemetry"
            );
            let request_window_days = telemetry_request_window_days
                .context("ANA telemetry request-window-days was not resolved")?;
            adapters::ana_hidroweb_telemetry::run_fetch(
                connection,
                request_id,
                &args.stations,
                &args.mode,
                &args.start,
                &args.end,
                &args.variables,
                request_window_days,
                args.refresh,
            )?
        }
    } else {
        ensure!(
            args.provider.eq_ignore_ascii_case("inmet"),
            "provider {:?} is not implemented; this build supports ANA conventional CSV and telemetry, plus INMET automatic archives",
            args.provider
        );
        ensure!(
            args.station_type.eq_ignore_ascii_case("automatic"),
            "station type {:?} is not implemented; use --station-type automatic",
            args.station_type
        );
        let downloads_dir = download_directory(&args.db)?;
        adapters::inmet_automatic_archives::run_fetch(
            connection,
            request_id,
            &args.stations,
            &args.mode,
            &args.start,
            &args.end,
            &args.variables,
            &downloads_dir,
            args.refresh,
        )?
    };
    Ok(RunResults {
        request_id: request_id.to_owned(),
        mode: args.mode.to_ascii_lowercase(),
        end: imported.end,
        years: imported.years,
        artifacts: imported.artifacts,
        stations: imported.stations,
        variables: imported.variables,
        counts: imported.counts,
        warnings: imported.warnings,
        failures: imported.failures,
    })
}

fn effective_telemetry_request_window_days(args: &FetchArgs) -> Result<Option<u64>> {
    let is_telemetry = args.provider.eq_ignore_ascii_case("ana")
        && args.station_type.eq_ignore_ascii_case("telemetry");
    if !is_telemetry {
        ensure!(
            args.request_window_days.is_none(),
            "--request-window-days is only valid for --provider ana --station-type telemetry"
        );
        return Ok(None);
    }
    let days = args
        .request_window_days
        .unwrap_or(adapters::ana_hidroweb_telemetry::DEFAULT_REQUEST_WINDOW_DAYS);
    ensure!(
        days >= adapters::ana_hidroweb_telemetry::MIN_REQUEST_WINDOW_DAYS,
        "--request-window-days must be at least {} to include the one-day padding on each end",
        adapters::ana_hidroweb_telemetry::MIN_REQUEST_WINDOW_DAYS
    );
    ensure!(
        days <= adapters::ana_hidroweb_telemetry::MAX_REQUEST_WINDOW_DAYS,
        "--request-window-days must not exceed {}",
        adapters::ana_hidroweb_telemetry::MAX_REQUEST_WINDOW_DAYS
    );
    Ok(Some(days))
}

fn download_directory(database: &Path) -> Result<PathBuf> {
    let canonical_database = fs::canonicalize(database).with_context(|| {
        format!(
            "resolving database identity for downloads at {}",
            database.display()
        )
    })?;
    let digest = Sha256::digest(canonical_database.as_os_str().as_encoded_bytes());
    let identity = format!("{digest:x}");
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("runs")
        .join(format!("{identity}.downloads")))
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

    fn fetch_args(
        provider: &str,
        station_type: &str,
        request_window_days: Option<u64>,
    ) -> FetchArgs {
        FetchArgs {
            provider: provider.to_owned(),
            station_type: station_type.to_owned(),
            stations: "all".to_owned(),
            mode: "historical".to_owned(),
            start: "2020-01-01".to_owned(),
            end: "2020-01-01".to_owned(),
            variables: "all".to_owned(),
            refresh: false,
            timezone: None,
            request_window_days,
            db: PathBuf::from("unused.sqlite"),
        }
    }

    #[test]
    fn telemetry_request_window_defaults_and_is_restricted_to_telemetry() {
        assert_eq!(
            effective_telemetry_request_window_days(&fetch_args("ana", "telemetry", None)).unwrap(),
            Some(adapters::ana_hidroweb_telemetry::DEFAULT_REQUEST_WINDOW_DAYS)
        );
        assert_eq!(
            effective_telemetry_request_window_days(&fetch_args("ANA", "TELEMETRY", Some(120)))
                .unwrap(),
            Some(120)
        );
        assert!(
            effective_telemetry_request_window_days(&fetch_args("ana", "conventional", Some(120)))
                .is_err()
        );
        assert!(
            effective_telemetry_request_window_days(&fetch_args("inmet", "automatic", Some(120)))
                .is_err()
        );
        assert!(
            effective_telemetry_request_window_days(&fetch_args("ana", "telemetry", Some(2)))
                .is_err()
        );
        assert!(
            effective_telemetry_request_window_days(&fetch_args(
                "ana",
                "telemetry",
                Some(i64::MAX as u64 + 1)
            ))
            .is_err()
        );
    }

    #[test]
    fn timezone_offset_can_start_with_a_hyphen_as_a_separate_argument() {
        let cli = Cli::try_parse_from([
            "inmet-observations",
            "fetch",
            "--provider",
            "ana",
            "--station-type",
            "telemetry",
            "--stations",
            "74100000",
            "--mode",
            "historical",
            "--start",
            "2026-01-01",
            "--end",
            "2026-01-01",
            "--variables",
            "all",
            "--timezone",
            "-03:00",
        ])
        .unwrap();
        let Command::Fetch(args) = cli.command else {
            panic!("fetch command was not parsed");
        };
        assert_eq!(args.timezone.as_deref(), Some("-03:00"));
    }

    #[test]
    fn download_directories_use_canonical_database_identity() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("runs")
            .join(format!("cli-download-identity-{}", std::process::id()));
        let first_dir = root.join("first");
        let second_dir = root.join("second");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        let first_db = first_dir.join("observations.sqlite");
        let second_db = second_dir.join("observations.sqlite");
        fs::write(&first_db, b"first").unwrap();
        fs::write(&second_db, b"second").unwrap();

        let first_downloads = download_directory(&first_db).unwrap();
        let second_downloads = download_directory(&second_db).unwrap();
        assert_ne!(first_downloads, second_downloads);

        #[cfg(unix)]
        {
            let alias = root.join("first-alias.sqlite");
            std::os::unix::fs::symlink(&first_db, &alias).unwrap();
            assert_eq!(download_directory(&alias).unwrap(), first_downloads);
        }

        fs::remove_dir_all(root).unwrap();
    }
}

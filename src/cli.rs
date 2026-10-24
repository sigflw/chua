use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use rusqlite::Connection;
use serde::Serialize;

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
    let telemetry_request_window_days = effective_telemetry_request_window_days(&args)?;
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
    if let Some(days) = telemetry_request_window_days {
        connection.execute(
            "UPDATE request SET request_window_days=?2 WHERE request_id=?1",
            rusqlite::params![request_id, days],
        )?;
    }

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
            } else if results.stations > 0
                || db::completed_manifest_count(&connection, &request_id)? > 0
            {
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
    telemetry_request_window_days: Option<u64>,
) -> Result<RunResults> {
    let imported = if args.provider.eq_ignore_ascii_case("ana") {
        if args.station_type.eq_ignore_ascii_case("conventional") {
            adapters::ana_hidroweb_conventional::run_fetch(
                connection,
                request_id,
                &args.stations,
                &args.mode,
                &args.start,
                &args.end,
                &args.variables,
                &download_directory(&args.db),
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
        adapters::inmet_automatic_archives::run_fetch(
            connection,
            request_id,
            &args.stations,
            &args.mode,
            &args.start,
            &args.end,
            &args.variables,
            &download_directory(&args.db),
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

fn download_directory(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(".downloads");
    PathBuf::from(name)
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
}

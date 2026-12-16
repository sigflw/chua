mod ana;
mod dashboard;
mod normalize;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use chua::{
    acquisition::{self, DateRange, Request, Source},
    store::{Collection, Selection},
};
use clap::{Args, Parser, Subcommand};
use std::{collections::BTreeMap, fs::File, ops::Range, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "chua",
    version,
    about = "Acquire, slice and export provider data in NetCDF collections"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Open a local collection dashboard in the default browser.
    Dashboard(dashboard::Options),
    /// Create an empty collection directory.
    Init(Location),
    /// Copy a schema-3 collection to a new directory with flat NetCDF paths.
    MigrateLayout {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        destination: PathBuf,
    },
    /// Fetch provider data and append it to a collection.
    Fetch(Intake),
    /// Import a retained provider file using the same native parsers.
    Import {
        #[command(flatten)]
        intake: Intake,
        #[arg(long)]
        file: PathBuf,
    },
    /// Import retained ANA spot gaugings, rating curves and cross-section surveys.
    ImportAnaInspection(ana::Options),
    /// List indexed datasets and their source time ranges.
    #[command(alias = "status")]
    List {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        files: bool,
        #[arg(long, requires = "files")]
        dataset: Option<String>,
    },
    /// Discover native station metadata without creating a collection.
    Catalog {
        #[arg(long)]
        source: Source,
        #[arg(long)]
        start: NaiveDate,
        #[arg(long)]
        end: NaiveDate,
        #[arg(long, value_delimiter = ',', default_value = "all")]
        stations: Vec<String>,
        #[command(flatten)]
        filter: Regional,
        #[arg(long, default_value = "runs/downloads")]
        downloads: PathBuf,
        #[arg(long)]
        reuse_downloads: bool,
        #[arg(long, default_value = "json")]
        format: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Report native observation coverage without filling or resampling.
    Coverage {
        #[command(flatten)]
        location: Location,
        #[arg(long, default_value = "csv")]
        format: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Read-only registry and NetCDF integrity checks.
    Check(Location),
    /// Export a dataset selection (CSV is currently implemented).
    #[command(alias = "slice")]
    Export {
        #[command(flatten)]
        window: Window,
        #[arg(long, default_value = "csv")]
        format: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Summarize a selected dataset without loading the complete collection.
    Summary(Window),
    /// Normalize a station series or grid to fixed time intervals without changing its collection.
    Normalize(normalize::Normalize),
}
#[derive(Args)]
struct Location {
    #[arg(long, default_value = "collection")]
    collection: PathBuf,
}
#[derive(Args)]
struct Regional {
    #[arg(long, value_delimiter = ',')]
    states: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    networks: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    catalog_ids: Vec<String>,
    #[arg(long)]
    max_cadence_seconds: Option<u32>,
}
impl Regional {
    fn filter(&self) -> acquisition::StationFilter {
        acquisition::StationFilter {
            states: self.states.clone(),
            networks: self.networks.clone(),
            catalog_ids: self.catalog_ids.clone(),
            max_cadence_seconds: self.max_cadence_seconds,
        }
    }
}
#[derive(Args)]
struct Bulk {
    #[command(flatten)]
    regional: Regional,
    #[arg(long)]
    reuse_downloads: bool,
    #[arg(long, default_value = "continue")]
    on_error: acquisition::ErrorPolicy,
    #[arg(long, default_value = "auto")]
    pardig_layout: acquisition::PardigLayout,
    /// Write/replace acquisition, coverage, station and NetCDF file reports.
    #[arg(long)]
    report_dir: Option<PathBuf>,
}
impl Bulk {
    fn options(&self) -> acquisition::AcquisitionOptions {
        acquisition::AcquisitionOptions {
            filter: self.regional.filter(),
            on_error: self.on_error,
            reuse_downloads: self.reuse_downloads,
            pardig_layout: self.pardig_layout,
        }
    }
}
#[derive(Args)]
struct Intake {
    #[command(flatten)]
    location: Location,
    #[command(flatten)]
    bulk: Bulk,
    #[arg(long)]
    source: Source,
    #[arg(long, value_delimiter = ',', default_value = "all")]
    stations: Vec<String>,
    #[arg(
        long,
        default_value = "1800-01-01",
        help = "Source calendar date, or latest to reread from the last stored day"
    )]
    start: String,
    #[arg(long, default_value = "now")]
    end: String,
    #[arg(long, value_delimiter = ',', default_value = "all")]
    variables: Vec<String>,
    #[arg(long, value_parser = parse_bbox, allow_hyphen_values = true)]
    bbox: Option<[f64; 4]>,
    #[arg(long)]
    cycle: Option<DateTime<Utc>>,
    #[arg(
        long,
        value_delimiter = ',',
        help = "Pressure levels in hPa; omit to select all published levels"
    )]
    pressure_levels: Vec<u16>,
    #[arg(
        long,
        help = "Timezone for source clock labels without an offset (fixed offset or IANA zone)",
        allow_hyphen_values = true
    )]
    source_timezone: Option<chua::store::Timezone>,
    #[arg(long, default_value = "runs/downloads")]
    downloads: PathBuf,
}
#[derive(Args)]
struct Window {
    #[command(flatten)]
    location: Location,
    #[arg(long)]
    dataset: String,
    #[arg(
        long,
        help = "Inclusive bound in the dataset's native time kind (offset timestamp, local clock or date)"
    )]
    start: Option<String>,
    #[arg(long, help = "Inclusive bound in the dataset's native time kind")]
    end: Option<String>,
    #[arg(long,value_parser=parse_axis,help="Half-open named coordinate index range, e.g. latitude=2:5")]
    axis: Vec<(String, Range<usize>)>,
}
fn parse_bbox(s: &str) -> std::result::Result<[f64; 4], String> {
    let values = s
        .split(',')
        .map(str::parse::<f64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    values
        .try_into()
        .map_err(|_| "use west,south,east,north".into())
}
fn parse_axis(s: &str) -> std::result::Result<(String, Range<usize>), String> {
    let (name, range) = s.split_once('=').ok_or("use axis=start:end")?;
    let (start, end) = range.split_once(':').ok_or("use axis=start:end")?;
    Ok((
        name.to_owned(),
        start.parse::<usize>().map_err(|e| e.to_string())?
            ..end.parse::<usize>().map_err(|e| e.to_string())?,
    ))
}
impl Window {
    fn selection(&self) -> Result<Selection> {
        let mut axes = BTreeMap::new();
        for (name, range) in &self.axis {
            ensure!(
                axes.insert(name.clone(), range.clone()).is_none(),
                "duplicate selection axis"
            );
        }
        Ok(Selection {
            start: self.start.clone(),
            end: self.end.clone(),
            axes,
        })
    }
}
impl Intake {
    fn request(&self, collection: &Collection) -> Result<Request> {
        let stations = selection(&self.stations)?;
        let variables = selection(&self.variables)?;
        let end = if self.end == "now" {
            Utc::now().date_naive()
        } else {
            NaiveDate::parse_from_str(&self.end, "%Y-%m-%d")?
        };
        let start = if self.start == "latest" {
            let entries: Vec<_> = collection
                .list()?
                .into_iter()
                .filter(|e| {
                    source_matches(self.source, &e.dataset.provider, &e.dataset.product)
                        && (stations.is_empty()
                            || e.dataset
                                .station
                                .as_ref()
                                .is_some_and(|s| stations.contains(&s.code)))
                        && (variables.is_empty() || variables.contains(&e.dataset.variable))
                })
                .collect();
            ensure!(
                !entries.is_empty(),
                "latest requires stored data for the selected source"
            );
            ensure!(
                !stations.is_empty() && !variables.is_empty(),
                "latest requires explicit stations and variables; use a date to discover new series"
            );
            for station in &stations {
                for variable in &variables {
                    ensure!(
                        entries.iter().any(|e| e
                            .dataset
                            .station
                            .as_ref()
                            .is_some_and(|s| &s.code == station)
                            && &e.dataset.variable == variable),
                        "latest has no data for {station}/{variable}"
                    );
                }
            }
            entries
                .iter()
                .map(|e| NaiveDate::parse_from_str(&e.last[..10], "%Y-%m-%d"))
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .min()
                .unwrap()
        } else {
            NaiveDate::parse_from_str(&self.start, "%Y-%m-%d")?
        };
        Ok(Request {
            source: self.source,
            range: DateRange::new(start, end)?,
            stations,
            variables,
            bbox: self.bbox,
            cycle: self.cycle,
            pressure_levels: self.pressure_levels.clone(),
            source_timezone: self.source_timezone.clone(),
        })
    }
}
fn selection(values: &[String]) -> Result<Vec<String>> {
    if values == ["all"] {
        return Ok(Vec::new());
    }
    ensure!(
        !values.iter().any(|v| v == "all"),
        "all cannot be combined with explicit selections"
    );
    Ok(values.to_vec())
}
fn source_matches(source: Source, provider: &str, product: &str) -> bool {
    match source {
        Source::AnaConventional => provider == "ana" && product == "conventional",
        Source::AnaTelemetry => provider == "ana" && product == "telemetry-json",
        Source::AnaXml => provider == "ana" && product == "telemetry-xml",
        Source::InmetAutomatic => provider == "inmet" && product == "automatic",
        Source::Bndmet => provider == "inmet" && product == "bndmet",
        Source::Ons => provider == "ons",
        Source::Imerg => provider == "nasa" && product == "imerg-early-v07",
        Source::Ecmwf => provider == "ecmwf" && product == "ifs",
        Source::Era5Icechunk => provider == "era5-icechunk",
        Source::IfsAnalysis => provider == "ecmwf" && product == "ifs-analysis",
        Source::Cabra => provider == "cabra",
        Source::Era5t => provider == "era5t",
        Source::Noaa => provider == "noaa",
        Source::CamelsBr => provider == "camels-br",
        Source::PardigNrt => provider == "google" && product == "pardig-nrt",
        Source::PardigLr => provider == "google" && product == "pardig-lr",
        Source::UnipluBr => provider == "uniplu-br",
    }
}
fn collection_for_intake(path: &std::path::Path) -> Result<Collection> {
    if path.join("registry.sqlite").exists() {
        Collection::open_writable(path)
    } else {
        Collection::create(path)
    }
}
#[derive(serde::Serialize)]
struct CatalogRow<'a> {
    provider: &'a str,
    code: &'a str,
    name: Option<&'a str>,
    state: Option<&'a str>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    catalog_id: Option<&'a str>,
    network: Option<&'a str>,
    cadence_seconds: Option<u32>,
    first: Option<&'a str>,
    last: Option<&'a str>,
}
fn write_table<T: serde::Serialize>(
    rows: &[T],
    format: &str,
    output: Option<&std::path::Path>,
) -> Result<()> {
    ensure!(matches!(format, "csv" | "json"), "use csv or json");
    let mut writer: Box<dyn std::io::Write> = if let Some(path) = output {
        Box::new(File::create(path)?)
    } else {
        Box::new(std::io::stdout().lock())
    };
    if format == "json" {
        serde_json::to_writer_pretty(&mut writer, rows)?;
        writer.write_all(b"\n")?;
    } else {
        let mut csv = csv::Writer::from_writer(writer);
        for row in rows {
            csv.serialize(row)?;
        }
        csv.flush()?;
    }
    Ok(())
}
fn report_acquisition(
    collection: &Collection,
    report: &acquisition::Report,
    dir: Option<&std::path::Path>,
) -> Result<()> {
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
        std::fs::write(
            dir.join("acquisition.json"),
            serde_json::to_vec_pretty(report)?,
        )?;
        write_table(&report.issues, "csv", Some(&dir.join("issues.csv")))?;
        write_table(
            &collection.files(None)?,
            "csv",
            Some(&dir.join("files.csv")),
        )?;
        write_table(
            &chua::analysis::coverage(collection, &Default::default())?,
            "csv",
            Some(&dir.join("coverage.csv")),
        )?;
        let mut stations: BTreeMap<_, _> = BTreeMap::new();
        for entry in collection.list()? {
            if let Some(s) = entry.dataset.station {
                stations.insert((s.provider.clone(), s.code.clone()), s);
            }
        }
        write_table(
            &stations.into_values().collect::<Vec<_>>(),
            "csv",
            Some(&dir.join("stations.csv")),
        )?;
    }
    println!("{}", serde_json::to_string_pretty(report)?);
    ensure!(
        !report.has_failures(),
        "some acquisition units failed; unaffected NetCDF results were retained (see report)"
    );
    Ok(())
}
pub fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Dashboard(options) => options.run()?,
        Command::ImportAnaInspection(options) => options.run()?,
        Command::Normalize(options) => options.run()?,
        Command::Init(location) => {
            Collection::create(&location.collection)?;
            println!("created {}", location.collection.display());
        }
        Command::MigrateLayout {
            location,
            destination,
        } => {
            let count = Collection::open(&location.collection)?.migrate_flat(&destination)?;
            println!("copied {count} NetCDF files to {}", destination.display());
        }
        Command::Fetch(intake) => {
            let mut collection = collection_for_intake(&intake.location.collection)?;
            let request = intake.request(&collection)?;
            let report = acquisition::fetch_with_options(
                &mut collection,
                &request,
                &intake.downloads,
                &intake.bulk.options(),
            )?;
            report_acquisition(&collection, &report, intake.bulk.report_dir.as_deref())?;
        }
        Command::Import { intake, file } => {
            let mut collection = collection_for_intake(&intake.location.collection)?;
            let request = intake.request(&collection)?;
            let report = acquisition::import_with_options(
                &mut collection,
                &request,
                &file,
                &intake.downloads,
                &intake.bulk.options(),
            )
            .with_context(|| format!("importing {}", file.display()))?;
            report_acquisition(&collection, &report, intake.bulk.report_dir.as_deref())?;
        }
        Command::List {
            location,
            files,
            dataset,
        } => {
            let c = Collection::open(location.collection)?;
            if files {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&c.files(dataset.as_deref())?)?
                );
            } else {
                println!("{}", serde_json::to_string_pretty(&c.list()?)?);
            }
        }
        Command::Catalog {
            source,
            start,
            end,
            stations,
            filter,
            downloads,
            reuse_downloads,
            format,
            output,
        } => {
            let mut request = Request::new(source, DateRange::new(start, end)?);
            request.stations = selection(&stations)?;
            let options = acquisition::AcquisitionOptions {
                filter: filter.filter(),
                reuse_downloads,
                ..Default::default()
            };
            let rows = acquisition::discover_stations(&request, &downloads, &options)?;
            let flat: Vec<_> = rows
                .iter()
                .map(|r| CatalogRow {
                    provider: &r.station.provider,
                    code: &r.station.code,
                    name: r.station.name.as_deref(),
                    state: r.station.uf.as_deref(),
                    latitude: r.station.latitude,
                    longitude: r.station.longitude,
                    catalog_id: r.catalog_id.as_deref(),
                    network: r.network.as_deref(),
                    cadence_seconds: r.cadence_seconds,
                    first: r.first.as_deref(),
                    last: r.last.as_deref(),
                })
                .collect();
            if format == "json" {
                write_table(&rows, &format, output.as_deref())?;
            } else {
                write_table(&flat, &format, output.as_deref())?;
            }
        }
        Command::Coverage {
            location,
            format,
            output,
        } => {
            let rows = chua::analysis::coverage(
                &Collection::open(location.collection)?,
                &Default::default(),
            )?;
            write_table(&rows, &format, output.as_deref())?;
        }
        Command::Check(location) => {
            let report = Collection::open(location.collection)?.check()?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            ensure!(
                report.errors.is_empty(),
                "collection integrity check failed"
            );
        }
        Command::Export {
            window,
            format,
            output,
        } => {
            ensure!(
                format == "csv",
                "export format {format:?} is not implemented; use csv"
            );
            let collection = Collection::open(&window.location.collection)?;
            let selection = window.selection()?;
            if let Some(path) = output {
                ensure!(
                    path.extension()
                        .is_none_or(|ext| ext != "nc" && ext != "sqlite"),
                    "CSV output needs a CSV destination"
                );
                let file = File::options().write(true).create_new(true).open(path)?;
                collection.export_csv(&window.dataset, &selection, file)?;
            } else {
                collection.export_csv(&window.dataset, &selection, std::io::stdout().lock())?;
            }
        }
        Command::Summary(window) => {
            let summary = chua::analysis::summarize(
                &Collection::open(&window.location.collection)?,
                &window.dataset,
                &window.selection()?,
            )?;
            println!(
                "count={} missing={} min={:?} max={:?} mean={:?}",
                summary.count, summary.missing, summary.minimum, summary.maximum, summary.mean
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chua::store::{Block, Dataset};

    fn intake(args: &[&str]) -> Intake {
        let mut argv = vec!["chua", "fetch"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).unwrap().command {
            Command::Fetch(intake) => intake,
            _ => unreachable!(),
        }
    }

    #[test]
    fn comma_separated_bbox_accepts_negative_coordinates() {
        let args = intake(&["--source", "ecmwf", "--bbox=-0.1,-0.1,0.35,0.35"]);
        assert_eq!(args.bbox, Some([-0.1, -0.1, 0.35, 0.35]));
        assert!(parse_bbox("1,2,3").is_err());
    }

    #[test]
    fn latest_requires_every_station_variable_pair_and_rereads_boundary_day() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("runs")
            .join(format!(
                "latest-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let mut collection = Collection::create(root).unwrap();
        for (station, variable, units) in [("1", "rain", "mm"), ("2", "flow", "m3/s")] {
            let dataset = Dataset {
                id: format!("ana/{station}/{variable}"),
                provider: "ana".into(),
                product: "telemetry-xml".into(),
                station: Some(chua::store::Station::new("ana", station)),
                variable: variable.into(),
                units: units.into(),
                statistic: "as_published".into(),
                time_basis: chua::store::TimeBasis::OffsetTimestamps,
                attributes: BTreeMap::new(),
            };
            collection
                .append(
                    &dataset,
                    &Block {
                        times: vec!["2025-01-02T17:00:00-03:00".into()],
                        axes: Vec::new(),
                        values: vec![Some(1.0)],
                    },
                )
                .unwrap();
        }
        let both = intake(&[
            "--source",
            "ana-xml",
            "--stations",
            "1,2",
            "--variables",
            "rain,flow",
            "--start",
            "latest",
            "--end",
            "2025-01-03",
        ]);
        assert!(
            both.request(&collection)
                .unwrap_err()
                .to_string()
                .contains("1/flow")
        );
        let one = intake(&[
            "--source",
            "ana-xml",
            "--stations",
            "1",
            "--variables",
            "rain",
            "--start",
            "latest",
            "--end",
            "2025-01-03",
        ]);
        assert_eq!(
            one.request(&collection).unwrap().range.start.to_string(),
            "2025-01-02"
        );
    }
}

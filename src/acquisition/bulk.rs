use super::{
    AcquisitionIssue, AcquisitionOptions, Batch, CatalogEntry, DateRange, ErrorPolicy,
    PardigLayout, Report, Request, Source, providers,
};
use crate::store::{Axis, Block, Collection, Dataset};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub(crate) struct Intake<'a> {
    pub request: &'a Request,
    pub options: &'a AcquisitionOptions,
    pub collection: &'a mut Collection,
    pub downloads: &'a Path,
    pub report: Report,
}
impl Intake<'_> {
    pub fn issue(
        &mut self,
        station: Option<&str>,
        variable: Option<&str>,
        range: DateRange,
        outcome: &str,
        message: impl Into<String>,
    ) -> Result<()> {
        let message = message.into();
        if outcome == "failed" && self.options.on_error == ErrorPolicy::Stop {
            bail!("{message}");
        }
        self.report.issues.push(AcquisitionIssue {
            station: station.map(str::to_owned),
            variable: variable.map(str::to_owned),
            start: range.start.to_string(),
            end: range.end.to_string(),
            source: self.request.source,
            outcome: match outcome {
                "failed" => super::AcquisitionOutcome::Failed,
                "empty" => super::AcquisitionOutcome::Empty,
                "excluded" => super::AcquisitionOutcome::Excluded,
                _ => unreachable!("invalid acquisition outcome"),
            },
            message,
        });
        Ok(())
    }
    pub fn window(
        &mut self,
        station: &str,
        variable: Option<&str>,
        range: DateRange,
        batches: Result<Vec<Batch>>,
    ) -> Result<()> {
        self.variable_unit(Some(station), variable, range, |emit| {
            for batch in batches? {
                emit(batch)?;
            }
            Ok(())
        })
    }
    pub fn unit(
        &mut self,
        station: Option<&str>,
        range: DateRange,
        operation: impl FnOnce(&mut dyn FnMut(Batch) -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        self.variable_unit(station, None, range, operation)
    }
    pub fn variable_unit(
        &mut self,
        station: Option<&str>,
        variable: Option<&str>,
        range: DateRange,
        operation: impl FnOnce(&mut dyn FnMut(Batch) -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        let mut stage = Stage::new(self.downloads)?;
        let result = operation(&mut |b| stage.push(self.request, self.options, b));
        if let Err(error) = result {
            // A broken staging disk is not a provider/station exclusion.
            if matches!(
                error.downcast_ref::<super::common::http::ProviderError>(),
                Some(super::common::http::ProviderError::Authentication(_))
            ) || error
                .chain()
                .any(|e| e.is::<rusqlite::Error>() || e.is::<std::io::Error>())
            {
                return Err(error);
            }
            return self.issue(station, variable, range, "failed", format!("{error:#}"));
        }
        stage.publish(self, station, variable, range)
    }
    pub fn grid(
        &mut self,
        operation: impl FnOnce(&mut dyn FnMut(Batch) -> Result<()>) -> Result<Vec<String>>,
    ) -> Result<()> {
        let mut buffered: Option<Batch> = None;
        let mut committed = Vec::new();
        let mut write_failed = false;
        let result = operation(&mut |batch| {
            let Some(batch) = super::fetch::selected(self.request, batch)? else {
                return Ok(());
            };
            if let Some(old) = &mut buffered {
                if old.dataset == batch.dataset
                    && old.block.axes == batch.block.axes
                    && old
                        .dataset
                        .time_basis
                        .key(old.block.times.last().unwrap())?
                        < batch.dataset.time_basis.key(&batch.block.times[0])?
                    && old.block.values.len() + batch.block.values.len() <= 1_048_576
                    && old.block.times.len() + batch.block.times.len() <= 65_536
                {
                    old.block.times.extend(batch.block.times);
                    old.block.values.extend(batch.block.values);
                    return Ok(());
                }
                if let Err(error) = self.write(std::slice::from_ref(old)) {
                    write_failed = true;
                    return Err(error);
                }
                committed.push(format!(
                    "{} [{} through {}]",
                    old.dataset.id,
                    old.block.times[0],
                    old.block.times.last().unwrap()
                ));
            }
            buffered = Some(batch);
            Ok(())
        });
        let mut warnings = match result {
            Ok(warnings) => warnings,
            Err(err) if !committed.is_empty() && !write_failed => {
                return self.issue(
                    None,
                    None,
                    self.request.range,
                    "failed",
                    format!(
                        "Grid read failed after publishing {}: {err:#}",
                        committed.join(", ")
                    ),
                );
            }
            Err(err) => return Err(err),
        };
        if let Some(batch) = buffered {
            self.write(&[batch])?;
        }
        self.report.warnings.append(&mut warnings);
        Ok(())
    }
    fn write(&mut self, batches: &[Batch]) -> Result<()> {
        self.report.files_written += self
            .collection
            .append_many(batches.iter().map(|b| (&b.dataset, &b.block)))?;
        for b in batches {
            self.report.batches += 1;
            self.report.samples += b.block.times.len();
            self.report.values += b.block.values.len();
        }
        Ok(())
    }
}

/// Private, disposable source spool. This is not a collection or an acquisition
/// checkpoint. It bounds memory and detects conflicts before publishing a unit.
pub(crate) struct Stage {
    _directory: tempfile::TempDir,
    db: Connection,
    definitions: BTreeMap<String, (i64, Dataset, Vec<Axis>)>,
}
impl Stage {
    pub fn new(path: &Path) -> Result<Self> {
        fs::create_dir_all(path)?;
        let directory = tempfile::tempdir_in(path)?;
        let db = Connection::open(directory.path().join("source-spool.sqlite"))?;
        // Entirely disposable; final publication uses the durable store writer.
        db.execute_batch("PRAGMA journal_mode=MEMORY; PRAGMA synchronous=OFF; PRAGMA cache_size=-8192; CREATE TABLE sample(dataset INTEGER,tick INTEGER,label TEXT,payload BLOB,PRIMARY KEY(dataset,tick)) WITHOUT ROWID;")?;
        Ok(Self {
            _directory: directory,
            db,
            definitions: BTreeMap::new(),
        })
    }
    pub fn push(
        &mut self,
        request: &Request,
        options: &AcquisitionOptions,
        batch: Batch,
    ) -> Result<()> {
        if !request.selected(&batch) {
            return Ok(());
        }
        batch.block.validate(&batch.dataset.time_basis)?;
        let next = self.definitions.len() as i64;
        let definition = self
            .definitions
            .entry(batch.dataset.id.clone())
            .or_insert_with(|| (next, batch.dataset.clone(), batch.block.axes.clone()));
        ensure!(
            definition.1 == batch.dataset && definition.2 == batch.block.axes,
            "source dataset definition changed within one unit"
        );
        let id = definition.0;
        // Keep excluded definitions to produce one diagnostic per dataset.
        if !options.filter.matches_dataset(&batch.dataset) {
            return Ok(());
        }
        let frame = batch.block.frame_size();
        let tx = self.db.unchecked_transaction()?;
        {
            let mut insert =
                tx.prepare_cached("INSERT OR IGNORE INTO sample VALUES(?1,?2,?3,?4)")?;
            for (i, label) in batch.block.times.iter().enumerate() {
                let date = chrono::NaiveDate::parse_from_str(&label[..10], "%Y-%m-%d")?;
                if !request.range.contains(date) {
                    continue;
                }
                let tick = batch.dataset.time_basis.key(label)?;
                let values = &batch.block.values[i * frame..(i + 1) * frame];
                let mut payload = Vec::with_capacity(frame * 9);
                for v in values {
                    payload.push(u8::from(v.is_some()));
                    payload.extend_from_slice(&v.unwrap_or(0.).to_le_bytes());
                }
                if insert.execute(params![id, tick, label, payload])? == 0 {
                    let (old_label, old): (String, Vec<u8>) = tx.query_row(
                        "SELECT label,payload FROM sample WHERE dataset=?1 AND tick=?2",
                        params![id, tick],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    ensure!(
                        old_label == *label && decode(&old)? == values,
                        "conflicting provider rows for {} at {label}",
                        batch
                            .dataset
                            .station
                            .as_ref()
                            .map_or("grid", |s| s.code.as_str())
                    );
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn publish(
        &self,
        intake: &mut Intake<'_>,
        station: Option<&str>,
        variable: Option<&str>,
        range: DateRange,
    ) -> Result<()> {
        let mut batches = Vec::new();
        let mut total_size = 0;
        for (id, dataset, axes) in self.definitions.values() {
            if station.is_some_and(|code| dataset.station.as_ref().is_none_or(|s| s.code != code)) {
                continue;
            }
            if !intake.options.filter.matches_dataset(dataset) {
                intake.issue(
                    station,
                    Some(&dataset.variable),
                    range,
                    "excluded",
                    "station/network metadata does not match selection",
                )?;
                continue;
            }
            if let Some(max) = intake.options.filter.max_cadence_seconds {
                let actual = if let Some(declared) = crate::analysis::declared_cadence(dataset) {
                    Some(u64::from(declared))
                } else {
                    self.station_cadence(dataset)?
                };
                if !actual.is_some_and(|s| s <= u64::from(max)) {
                    intake.issue(
                        station,
                        Some(&dataset.variable),
                        range,
                        "excluded",
                        format!("cadence exceeds {max}s or cannot be verified"),
                    )?;
                    continue;
                }
            }
            let size: i64 = self.db.query_row(
                "SELECT coalesce(sum(length(label)+length(payload)+64),0) FROM sample WHERE dataset=?1",
                [id],
                |r| r.get(0),
            )?;
            total_size += size;
            if total_size > 64 * 1024 * 1024 {
                return intake.issue(
                    station,
                    variable,
                    range,
                    "failed",
                    "source unit exceeds publication memory bound; narrow the date window",
                );
            }
            let frame = axes.iter().map(|a| a.values.len()).product::<usize>();
            let limit = (1_048_576 / frame).clamp(1, 65_536);
            let mut block = Block {
                times: Vec::new(),
                axes: axes.clone(),
                values: Vec::new(),
            };
            let mut q = self
                .db
                .prepare("SELECT label,payload FROM sample WHERE dataset=?1 ORDER BY tick")?;
            for row in q.query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })? {
                let (label, payload) = row?;
                block.times.push(label);
                block.values.extend(decode(&payload)?);
                if block.times.len() == limit {
                    batches.push(Batch {
                        dataset: dataset.clone(),
                        block,
                    });
                    block = Block {
                        times: Vec::new(),
                        axes: axes.clone(),
                        values: Vec::new(),
                    };
                }
            }
            if !block.times.is_empty() {
                batches.push(Batch {
                    dataset: dataset.clone(),
                    block,
                });
            }
        }
        if batches.is_empty() {
            intake.issue(
                station,
                variable,
                range,
                "empty",
                "no selected usable observations",
            )?;
        } else {
            intake.write(&batches)?;
        }
        Ok(())
    }
    fn station_cadence(&self, dataset: &Dataset) -> Result<Option<u64>> {
        // Cadence selects stations. A missing variable must not exclude an
        // otherwise qualifying station's native missing-value observations.
        let mut ticks = BTreeSet::new();
        let mut q = self
            .db
            .prepare("SELECT tick,payload FROM sample WHERE dataset=?1")?;
        for (id, peer, _) in self.definitions.values() {
            if peer.station.as_ref().map(|s| (&s.provider, &s.code))
                != dataset.station.as_ref().map(|s| (&s.provider, &s.code))
                || peer.time_basis != dataset.time_basis
            {
                continue;
            }
            for row in q.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))? {
                let (tick, payload) = row?;
                if payload.as_chunks::<9>().0.iter().any(|p| p[0] == 1) {
                    ticks.insert(tick);
                }
            }
        }
        let mut cadence = crate::analysis::Cadence::default();
        for tick in ticks {
            cadence.push(tick, &dataset.time_basis);
        }
        Ok(cadence.mode())
    }
}
fn decode(bytes: &[u8]) -> Result<Vec<Option<f64>>> {
    ensure!(bytes.len().is_multiple_of(9), "invalid source spool record");
    Ok(bytes
        .as_chunks::<9>()
        .0
        .iter()
        .map(|b| {
            if b[0] == 0 {
                None
            } else {
                Some(f64::from_le_bytes(b[1..].try_into().unwrap()))
            }
        })
        .collect())
}

pub(crate) fn validate_options(request: &Request, options: &AcquisitionOptions) -> Result<()> {
    request.validate()?;
    options.filter.validate()?;
    use super::options::StationOption::*;
    let supported = match request.source {
        Source::AnaXml => providers::ana::telemetry_xml::STATION_OPTIONS,
        Source::Bndmet => providers::inmet::bndmet::STATION_OPTIONS,
        Source::InmetAutomatic => providers::inmet::automatic::STATION_OPTIONS,
        Source::AnaTelemetry => providers::ana::telemetry_json::STATION_OPTIONS,
        Source::UnipluBr => providers::uniplu_br::STATION_OPTIONS,
        _ => &[],
    };
    for (option, requested) in [
        (State, !options.filter.states.is_empty()),
        (Network, !options.filter.networks.is_empty()),
        (CatalogId, !options.filter.catalog_ids.is_empty()),
        (Cadence, options.filter.max_cadence_seconds.is_some()),
    ] {
        ensure!(
            !requested || supported.contains(&option),
            "{:?} does not support {option:?} filtering",
            request.source
        );
    }
    ensure!(
        matches!(request.source, Source::PardigNrt | Source::PardigLr)
            || options.pardig_layout == PardigLayout::Auto,
        "PARDIG layout option used with another source"
    );
    Ok(())
}

pub fn fetch_with_options(
    collection: &mut Collection,
    request: &Request,
    path: &Path,
    options: &AcquisitionOptions,
) -> Result<Report> {
    execute(collection, request, path, None, options)
}
pub fn import_with_options(
    collection: &mut Collection,
    request: &Request,
    file: &Path,
    path: &Path,
    options: &AcquisitionOptions,
) -> Result<Report> {
    execute(collection, request, path, Some(file), options)
}
fn execute(
    collection: &mut Collection,
    request: &Request,
    path: &Path,
    file: Option<&Path>,
    options: &AcquisitionOptions,
) -> Result<Report> {
    validate_options(request, options)?;
    fs::create_dir_all(path)?;
    let before: BTreeSet<_> = collection
        .files(None)?
        .into_iter()
        .map(|f| f.path)
        .collect();
    let mut intake = Intake {
        request,
        options,
        collection,
        downloads: path,
        report: Report::default(),
    };
    match request.source {
        Source::AnaXml => providers::ana::telemetry_xml::bulk(&mut intake, file)?,
        Source::Bndmet => providers::inmet::bndmet::bulk(&mut intake, file)?,
        Source::AnaTelemetry => providers::ana::telemetry_json::bulk(&mut intake, file)?,
        Source::InmetAutomatic => providers::inmet::automatic::bulk(&mut intake, file)?,
        Source::UnipluBr => providers::uniplu_br::bulk(&mut intake, file)?,
        Source::Imerg
        | Source::Ecmwf
        | Source::Noaa
        | Source::Era5t
        | Source::IfsAnalysis
        | Source::Era5Icechunk => intake.grid(|emit| match file {
            Some(file) => super::fetch::import_file_batches(request, file, emit),
            None => super::fetch::fetch_batches(request, path, emit),
        })?,
        Source::PardigNrt | Source::PardigLr => {
            intake.grid(|emit| {
                providers::google::fetch_bulk(request, path, file, options.pardig_layout, emit)
            })?;
        }
        _ => {
            intake.report = if let Some(file) = file {
                super::import_file(intake.collection, request, file)?
            } else {
                super::fetch(intake.collection, request, path)?
            };
        }
    }
    intake.report.netcdf_directory = Some(intake.collection.root().join("data"));
    if intake.report.files_written == 0 {
        intake.report.files_written = intake
            .collection
            .files(None)?
            .iter()
            .filter(|f| !before.contains(&f.path))
            .count();
    }
    Ok(intake.report)
}

pub fn discover_stations(
    request: &Request,
    path: &Path,
    options: &AcquisitionOptions,
) -> Result<Vec<CatalogEntry>> {
    validate_options(request, options)?;
    fs::create_dir_all(path)?;
    let entries = match request.source {
        Source::AnaTelemetry => providers::ana::telemetry_json::discover(request, path, options)?,
        Source::InmetAutomatic => providers::inmet::automatic::discover(request, path, options)?,
        Source::UnipluBr => providers::uniplu_br::discover(request, path, options)?,
        _ => bail!("this source does not expose a station catalog"),
    };
    Ok(entries
        .into_iter()
        .filter(|e| {
            (request.stations.is_empty() || request.stations.contains(&e.station.code))
                && options.filter.matches_catalog(e)
        })
        .collect())
}

/// Retain complete native inputs; reuse is explicit because providers revise data.
pub(crate) fn download(url: &str, path: &Path, reuse: bool, limit: u64) -> Result<()> {
    if reuse && path.is_file() {
        return Ok(());
    }
    let parent = path.parent().context("download path has no parent")?;
    fs::create_dir_all(parent)?;
    let mut last = None;
    for _ in 0..3 {
        let result = (|| -> Result<()> {
            let client = super::common::http::client(20, 7200, true)?;
            let response = super::common::http::send(client.get(url))?;
            super::common::http::install_archive(response, path, limit)
        })();
        match result {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

#[cfg(test)]
mod grid_failure_tests {
    use super::*;
    #[test]
    fn reports_published_dataset_if_next_grid_read_fails() -> Result<()> {
        std::fs::create_dir_all("runs")?;
        let dir = tempfile::tempdir_in("runs")?;
        let mut collection = Collection::create(dir.path().join("collection"))?;
        let date = "2024-01-01".parse()?;
        let request = Request::new(Source::Era5Icechunk, DateRange::new(date, date)?);
        let options = AcquisitionOptions::default();
        let mut intake = Intake {
            request: &request,
            options: &options,
            collection: &mut collection,
            downloads: dir.path(),
            report: Report::default(),
        };
        intake.grid(|emit| {
            for field in ["first", "second"] {
                emit(Batch {
                    dataset: Dataset {
                        id: field.into(),
                        provider: "fixture".into(),
                        product: "test".into(),
                        station: None,
                        variable: field.into(),
                        units: "K".into(),
                        statistic: "instantaneous".into(),
                        time_basis: crate::store::TimeBasis::OffsetTimestamps,
                        attributes: Default::default(),
                    },
                    block: Block {
                        times: vec!["2024-01-01T00:00:00Z".into()],
                        axes: vec![],
                        values: vec![Some(0.)],
                    },
                })?;
            }
            bail!("interrupted source")
        })?;
        assert_eq!(intake.report.files_written, 1);
        assert!(intake.report.has_failures());
        assert!(
            intake.report.issues[0]
                .message
                .contains("first [2024-01-01T00:00:00Z")
        );
        assert_eq!(collection.files(None)?[0].dataset, "first");
        Ok(())
    }
}

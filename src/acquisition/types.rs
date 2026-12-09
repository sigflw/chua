use crate::store::{Block, Collection, Dataset, Timezone};
use anyhow::{Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    AnaConventional,
    #[value(alias = "ana-hidroweb")]
    AnaTelemetry,
    AnaXml,
    InmetAutomatic,
    Bndmet,
    Ons,
    Imerg,
    Ecmwf,
    Noaa,
    CamelsBr,
    UnipluBr,
    Era5Icechunk,
    IfsAnalysis,
    Cabra,
    Era5t,
    #[value(alias = "pardig")]
    PardigNrt,
    PardigLr,
}
impl FromStr for Source {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        <Self as clap::ValueEnum>::from_str(s, false)
            .map_err(|_| anyhow::anyhow!("unknown source {s:?}"))
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub source: Source,
    pub range: DateRange,
    /// Empty selects all available stations where the provider supports discovery.
    pub stations: Vec<String>,
    /// Empty selects all implemented variables from this source.
    pub variables: Vec<String>,
    pub bbox: Option<[f64; 4]>,
    pub cycle: Option<DateTime<Utc>>,
    /// Selected pressure levels in hPa; empty selects all published levels.
    pub pressure_levels: Vec<u16>,
    /// Explicit source zone for route timestamps that have no embedded offset.
    pub source_timezone: Option<Timezone>,
}
impl Request {
    pub fn new(source: Source, range: DateRange) -> Self {
        Self {
            source,
            range,
            stations: Vec::new(),
            variables: Vec::new(),
            bbox: None,
            cycle: None,
            pressure_levels: Vec::new(),
            source_timezone: None,
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.range.start <= self.range.end, "start is after end");
        ensure!(
            self.pressure_levels.is_empty()
                || matches!(
                    self.source,
                    Source::Era5Icechunk | Source::IfsAnalysis | Source::Era5t
                ),
            "this source does not support pressure-level selection"
        );
        let mut levels = std::collections::HashSet::new();
        ensure!(
            self.pressure_levels
                .iter()
                .all(|level| (1..=1100).contains(level) && levels.insert(*level)),
            "pressure levels must be distinct values in 1..=1100 hPa"
        );
        for code in &self.stations {
            ensure!(
                !code.is_empty()
                    && code.len() <= 32
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid station identifier"
            );
        }
        if let Some(zone) = &self.source_timezone {
            zone.validate()?;
        }
        if let Some(bbox) = self.bbox {
            crate::acquisition::common::grib::validate_bbox(bbox)?;
        }
        Ok(())
    }
    pub(crate) fn selected(&self, batch: &Batch) -> bool {
        self.variables.is_empty() || self.variables.contains(&batch.dataset.variable)
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub batches: usize,
    pub samples: usize,
    pub warnings: Vec<String>,
    pub issues: Vec<super::AcquisitionIssue>,
    pub values: usize,
    pub files_written: usize,
    pub netcdf_directory: Option<std::path::PathBuf>,
}
impl Report {
    /// Empty responses and selection exclusions are not acquisition failures.
    pub fn has_failures(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.outcome == super::AcquisitionOutcome::Failed)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct DateRange {
    pub start: NaiveDate,
    pub end: NaiveDate,
}
impl DateRange {
    pub fn new(start: NaiveDate, end: NaiveDate) -> Result<Self> {
        ensure!(start <= end, "start is after end");
        Ok(Self { start, end })
    }
    pub fn contains(&self, date: NaiveDate) -> bool {
        self.start <= date && date <= self.end
    }
}
#[derive(Clone, Debug)]
pub struct Batch {
    pub dataset: Dataset,
    pub block: Block,
}
impl Batch {
    pub fn store(&self, collection: &mut Collection) -> Result<()> {
        collection.append(&self.dataset, &self.block)
    }
}

impl Request {
    pub(crate) fn reject_source_timezone(&self) -> Result<()> {
        ensure!(
            self.source_timezone.is_none(),
            "this source already declares its timezone; do not supply --source-timezone"
        );
        Ok(())
    }
    pub(crate) fn station(&self) -> Result<&str> {
        ensure!(
            self.stations.len() == 1,
            "this source file requires exactly one explicit station"
        );
        Ok(&self.stations[0])
    }
    pub(crate) fn variables(&self, allowed: &[&str]) -> Result<()> {
        for v in &self.variables {
            ensure!(
                allowed.contains(&v.as_str()),
                "unsupported variable {v:?} for {:?}",
                self.source
            );
        }
        Ok(())
    }
}

//! Provider-native data acquisition. Parsing preserves source times and values.
pub mod ana_conventional;
mod ana_hidroweb;
pub mod ana_telemetry;
mod fetch;
pub mod grid;
pub mod http;
pub mod imerg;
pub mod inmet;
pub mod station;
pub use fetch::{Request, Source, fetch, import_file};

use anyhow::{Result, ensure};
use chrono::NaiveDate;
use chua_store::{Block, Collection, Dataset, time_key};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForecastProvider {
    Ecmwf,
    Noaa,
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

pub(crate) struct SeriesBuilder {
    pub dataset: Dataset,
    rows: BTreeMap<i64, (String, Option<f64>)>,
}
impl SeriesBuilder {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: &str,
        provider: &str,
        product: &str,
        station: &str,
        variable: &str,
        units: &str,
        statistic: &str,
        time_basis: &str,
    ) -> Self {
        Self {
            dataset: Dataset {
                id: id.into(),
                provider: provider.into(),
                product: product.into(),
                station: Some(station.into()),
                variable: variable.into(),
                units: units.into(),
                statistic: statistic.into(),
                time_basis: time_basis.into(),
                attributes: BTreeMap::new(),
            },
            rows: BTreeMap::new(),
        }
    }
    fn push(&mut self, time: &str, value: Option<f64>) -> Result<()> {
        ensure!(value.is_none_or(f64::is_finite), "nonfinite measurement");
        let key = time_key(time)?;
        if let Some((old_time, old)) = self.rows.get(&key) {
            ensure!(
                old_time == time && *old == value,
                "conflicting provider rows at {time}"
            );
        }
        self.rows.insert(key, (time.into(), value));
        Ok(())
    }
    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    fn finish(self) -> Result<Batch> {
        let (times, values) = self.rows.into_values().unzip();
        let block = Block {
            times,
            values,
            axes: Vec::new(),
        };
        block.validate()?;
        Ok(Batch {
            dataset: self.dataset,
            block,
        })
    }
}

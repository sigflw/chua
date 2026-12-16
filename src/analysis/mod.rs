//! Calculations over explicit windows; timezone alignment is explicit.
mod coverage;
mod declared;
mod temporal;
mod time;
use crate::store::{Collection, Selection};
use anyhow::Result;
pub(crate) use coverage::{Cadence, declared_cadence};
pub use coverage::{DatasetCoverage, coverage};
pub use temporal::{
    NormalizedBlock, TemporalMethod, TemporalNormalizer, TemporalOptions, TimestampPosition,
    normalize_time, visit_normalized,
};
pub use time::{
    AlignedBlock, AlignedTime, AlignmentOptions, TimeInterval, TimeSelection, align_time,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub count: usize,
    pub missing: usize,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub mean: Option<f64>,
}

pub fn summarize(collection: &Collection, dataset: &str, selection: &Selection) -> Result<Summary> {
    let mut result = Summary::default();
    collection.visit(dataset, selection, |block| {
        for v in block.values {
            if let Some(v) = v {
                result.count += 1;
                result.minimum = Some(result.minimum.map_or(v, |a| a.min(v)));
                result.maximum = Some(result.maximum.map_or(v, |a| a.max(v)));
                let n = result.count as f64;
                result.mean = Some(result.mean.map_or(v, |mean| mean * (1.0 - 1.0 / n) + v / n));
            } else {
                result.missing += 1;
            }
        }
        Ok(())
    })?;
    Ok(result)
}

use crate::store::{Block, Collection, Dataset, Filter, Selection, TimeBasis};
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize)]
pub struct DatasetCoverage {
    pub dataset: String,
    pub provider: String,
    pub station: Option<String>,
    pub variable: String,
    pub units: String,
    pub time_kind: String,
    pub first: Option<String>,
    pub last: Option<String>,
    pub samples: usize,
    pub values: usize,
    pub valid_values: usize,
    pub missing_values: usize,
    pub zeros: usize,
    pub declared_cadence_seconds: Option<u32>,
    pub observed_cadence_seconds: Option<u64>,
    pub gaps: usize,
    pub longest_gap_seconds: Option<u64>,
}

pub(crate) fn declared_cadence(dataset: &Dataset) -> Option<u32> {
    if let Some(c) = dataset
        .attributes
        .get("cadence_seconds")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
    {
        return Some(c);
    }
    if let Some(c) = dataset
        .attributes
        .get("time_step")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
    {
        return c.checked_mul(60);
    }
    if dataset.provider == "inmet" && dataset.product == "automatic" {
        return Some(3600);
    }
    if matches!(dataset.time_basis, TimeBasis::CalendarDate { .. }) {
        return Some(86400);
    }
    None
}

/// Uses full-precision native keys. Intra-second observations are retained but
/// do not define nominal station cadence. A local clock stays a local clock.
#[derive(Default)]
pub(crate) struct Cadence {
    previous: Option<i64>,
    intervals: BTreeMap<u64, usize>,
}
impl Cadence {
    pub(crate) fn push(&mut self, key: i64, basis: &TimeBasis) {
        if let Some(old) = self.previous {
            let delta = key.saturating_sub(old);
            let seconds = if matches!(basis, TimeBasis::CalendarDate { .. }) {
                delta.saturating_mul(86400)
            } else {
                delta / 1_000_000_000
            };
            if seconds > 0 {
                *self.intervals.entry(seconds as u64).or_default() += 1;
            }
        }
        self.previous = Some(key);
    }
    pub(crate) fn mode(&self) -> Option<u64> {
        self.intervals
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(k, _)| *k)
    }
}

pub fn coverage(collection: &Collection, filter: &Filter<'_>) -> Result<Vec<DatasetCoverage>> {
    let mut results = Vec::new();
    for entry in collection.find(filter)? {
        let d = entry.dataset;
        let mut result = DatasetCoverage {
            dataset: d.id.clone(),
            provider: d.provider.clone(),
            station: d.station.as_ref().map(|s| s.code.clone()),
            variable: d.variable.clone(),
            units: d.units.clone(),
            time_kind: d.time_basis.kind().into(),
            declared_cadence_seconds: declared_cadence(&d),
            ..Default::default()
        };
        let mut cadence = Cadence::default();
        collection.visit(&d.id, &Selection::default(), |block: Block| {
            let frame = block.frame_size();
            for (i, label) in block.times.iter().enumerate() {
                result.first.get_or_insert_with(|| label.clone());
                result.last = Some(label.clone());
                result.samples += 1;
                if block.values[i * frame..(i + 1) * frame]
                    .iter()
                    .any(Option::is_some)
                {
                    cadence.push(d.time_basis.key(label)?, &d.time_basis);
                }
            }
            for value in block.values {
                result.values += 1;
                if let Some(v) = value {
                    result.valid_values += 1;
                    result.zeros += usize::from(v == 0.);
                } else {
                    result.missing_values += 1;
                }
            }
            Ok(())
        })?;
        result.observed_cadence_seconds = cadence.mode();
        if let Some(nominal) = result
            .declared_cadence_seconds
            .map(u64::from)
            .or(result.observed_cadence_seconds)
        {
            result.gaps = cadence
                .intervals
                .iter()
                .filter(|(delta, _)| **delta > nominal)
                .map(|(_, count)| count)
                .sum();
        }
        result.longest_gap_seconds = cadence.intervals.keys().next_back().copied();
        results.push(result);
    }
    Ok(results)
}

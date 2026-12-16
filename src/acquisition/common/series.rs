use crate::acquisition::Batch;
use crate::store::{Block, Dataset, TimeBasis};
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
pub(crate) struct SeriesBuilder {
    pub dataset: Dataset,
    rows: BTreeMap<i64, (String, Option<f64>)>,
}
impl SeriesBuilder {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: &str,
        provider: &str,
        product: &str,
        station: &str,
        variable: &str,
        units: &str,
        statistic: &str,
        time_basis: TimeBasis,
    ) -> Self {
        Self::from_dataset(Dataset {
            id: id.into(),
            provider: provider.into(),
            product: product.into(),
            station: Some(crate::store::Station::new(provider, station)),
            variable: variable.into(),
            units: units.into(),
            statistic: statistic.into(),
            time_basis,
            attributes: BTreeMap::new(),
        })
    }
    pub(crate) fn from_dataset(dataset: Dataset) -> Self {
        Self {
            dataset,
            rows: BTreeMap::new(),
        }
    }
    pub(crate) fn with_cadence(mut self, seconds: u32) -> Self {
        self.dataset
            .attributes
            .insert("cadence_seconds".into(), seconds.to_string());
        self
    }
    pub(crate) fn push(&mut self, time: &str, value: Option<f64>) -> Result<()> {
        ensure!(value.is_none_or(f64::is_finite), "nonfinite measurement");
        let key = self.dataset.time_basis.key(time)?;
        if let Some((_, old)) = self.rows.get(&key) {
            ensure!(*old == value, "conflicting provider rows at {time}");
        }
        self.rows.insert(key, (time.into(), value));
        Ok(())
    }
    pub(crate) fn contains_time(&self, time: &str) -> Result<bool> {
        Ok(self.rows.contains_key(&self.dataset.time_basis.key(time)?))
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub(crate) fn finish(self) -> Result<Batch> {
        let (times, values) = self.rows.into_values().unzip();
        let block = Block {
            times,
            values,
            axes: Vec::new(),
        };
        block.validate(&self.dataset.time_basis)?;
        Ok(Batch {
            dataset: self.dataset,
            block,
        })
    }
}

/// The opt-in fallback zone also defines the provider request's calendar for
/// absolute labels. Native labels and offsets remain unchanged.
pub(crate) fn in_default_zone_range(
    label: &str,
    range: crate::acquisition::DateRange,
    zone: Option<&crate::store::Timezone>,
) -> Result<bool> {
    if let (Ok(at), Some(zone)) = (crate::store::time::parse_offset(label), zone) {
        zone.validate()?;
        let date = match zone {
            crate::store::Timezone::FixedOffset(seconds) => at
                .with_timezone(&chrono::FixedOffset::east_opt(*seconds).unwrap())
                .date_naive(),
            crate::store::Timezone::Iana(zone) => at.with_timezone(zone).date_naive(),
        };
        Ok(range.contains(date))
    } else {
        crate::acquisition::common::windows::in_range(label, range)
    }
}

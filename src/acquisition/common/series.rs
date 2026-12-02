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
        Self {
            dataset: Dataset {
                id: id.into(),
                provider: provider.into(),
                product: product.into(),
                station: Some(crate::store::Station::new(provider, station)),
                variable: variable.into(),
                units: units.into(),
                statistic: statistic.into(),
                time_basis,
                attributes: BTreeMap::new(),
            },
            rows: BTreeMap::new(),
        }
    }
    pub(crate) fn push(&mut self, time: &str, value: Option<f64>) -> Result<()> {
        ensure!(value.is_none_or(f64::is_finite), "nonfinite measurement");
        let key = self.dataset.time_basis.key(time)?;
        if let Some((old_time, old)) = self.rows.get(&key) {
            ensure!(
                old_time == time && *old == value,
                "conflicting provider rows at {time}"
            );
        }
        self.rows.insert(key, (time.into(), value));
        Ok(())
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

//! Ordered, leased reads for analysis spanning related dataset fragments.
use super::{Block, Collection, Dataset, Selection, TimeBasis, Timezone, netcdf};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use rusqlite::params;
use std::{collections::VecDeque, fs, path::PathBuf};

struct Cursor {
    dataset: Dataset,
    chunks: VecDeque<PathBuf>,
    path: Option<PathBuf>,
    times: Vec<String>,
    index: usize,
    keys: Vec<i64>,
    selection: Selection,
    buffer: Option<(usize, Block)>,
}
impl Cursor {
    fn load_labels(&mut self) -> Result<()> {
        if self.index < self.times.len() {
            return Ok(());
        }
        self.buffer = None;
        self.times.clear();
        self.keys.clear();
        self.path = None;
        while let Some(path) = self.chunks.pop_front() {
            self.times = netcdf::labels_with_context(&path, &self.selection)?;
            self.keys = self.dataset.time_basis.keys(&self.times)?;
            self.index = 0;
            if !self.times.is_empty() {
                self.path = Some(path);
                break;
            }
        }
        Ok(())
    }
}
fn bound(at: DateTime<FixedOffset>, basis: &TimeBasis, lower: bool) -> Result<String> {
    Ok(match basis {
        TimeBasis::OffsetTimestamps => at.to_rfc3339(),
        TimeBasis::LocalDateTime { timezone } => {
            let local = match timezone {
                Timezone::FixedOffset(offset) => at
                    .with_timezone(
                        &FixedOffset::east_opt(*offset).context("invalid source offset")?,
                    )
                    .naive_local(),
                Timezone::Iana(zone) => at.with_timezone(zone).naive_local(),
            };
            // Include a native-calendar day for offset transitions at the bounds.
            local
                .checked_add_signed(Duration::days(if lower { -1 } else { 1 }))
                .context("source search bound outside calendar")?
                .format("%Y-%m-%dT%H:%M:%S%.f")
                .to_string()
        }
        TimeBasis::CalendarDate { .. } => (at.with_timezone(&Utc)
            + Duration::days(if lower { -1 } else { 1 }))
        .date_naive()
        .to_string(),
    })
}
impl Collection {
    /// Merge native frames under one read lease, including boundary context.
    /// Bound payload buffering across active cursors, with at least one frame per stream.
    /// The callback receives whether this is the dataset's final selected frame.
    pub(crate) fn visit_ordered(
        &self,
        ids: &[String],
        selection: &Selection,
        start: DateTime<FixedOffset>,
        end: DateTime<FixedOffset>,
        mut emit: impl FnMut(&Dataset, Block, bool) -> Result<()>,
    ) -> Result<()> {
        let lock = fs::File::open(self.root.join(".write.lock"))?;
        lock.lock_shared()?;
        let mut cursors = Vec::<Cursor>::new();
        for id in ids {
            let dataset = self.dataset(id)?;
            if let Some(first) = cursors.first() {
                ensure!(
                    dataset.time_basis == first.dataset.time_basis,
                    "related datasets must use the same source time basis"
                );
            }
            let mut selected = selection.clone();
            selected.start = Some(bound(start, &dataset.time_basis, true)?);
            selected.end = Some(bound(end, &dataset.time_basis, false)?);
            let low = dataset.time_basis.key(selected.start.as_ref().unwrap())?;
            let high = dataset.time_basis.key(selected.end.as_ref().unwrap())?;
            // Include adjacent artifacts for a predecessor and the first interval
            // ending after the output window, without scanning the entire history.
            let mut query=self.db.prepare("SELECT file FROM artifact WHERE dataset=?1 AND last>=coalesce((SELECT max(last) FROM artifact WHERE dataset=?1 AND last<?2),?2) AND first<=coalesce((SELECT min(first) FROM artifact WHERE dataset=?1 AND first>?3),?3) ORDER BY first")?;
            let paths = query
                .query_map(params![id, low, high], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut cursor = Cursor {
                dataset,
                chunks: paths.into_iter().map(|p| self.root.join(p)).collect(),
                path: None,
                times: Vec::new(),
                index: 0,
                keys: Vec::new(),
                selection: selected,
                buffer: None,
            };
            cursor.load_labels()?;
            // Metadata discovery needs coordinates but never a whole value field.
            // An inverted empty-axis selection is not used to fake a time query.
            let metadata_path = if let Some(path) = &cursor.path {
                Some(path.clone())
            } else {
                self.chunks(id, i64::MIN, i64::MAX)?
                    .first()
                    .map(|c| self.root.join(&c.file))
            };
            if let Some(path) = metadata_path {
                let mut axes = netcdf::axes(&path)?;
                ensure!(
                    selection
                        .axes
                        .keys()
                        .all(|key| axes.iter().any(|a| &a.name == key)),
                    "unknown selection axis"
                );
                for axis in &mut axes {
                    if let Some(range) = selection.axes.get(&axis.name) {
                        ensure!(
                            range.start <= range.end && range.end <= axis.values.len(),
                            "slice outside axis {}",
                            axis.name
                        );
                        axis.values = axis.values[range.clone()].to_vec();
                    }
                }
                emit(
                    &cursor.dataset,
                    Block {
                        times: Vec::new(),
                        axes,
                        values: Vec::new(),
                    },
                    false,
                )?;
            }
            cursors.push(cursor);
        }
        loop {
            let next = cursors
                .iter()
                .enumerate()
                .filter(|(_, c)| c.path.is_some())
                .min_by_key(|(i, c)| {
                    // At a shared boundary, finish the interval ending here
                    // before consuming one that starts here.
                    let starts_here = c.dataset.attributes.contains_key("interval_seconds")
                        && c.dataset
                            .attributes
                            .get("timestamp_position")
                            .map(String::as_str)
                            == Some("interval_start");
                    (c.keys[c.index], starts_here, *i)
                })
                .map(|(i, _)| i);
            let Some(i) = next else { break };
            let c = &mut cursors[i];
            let path = c.path.as_ref().context("missing source artifact")?;
            if c.buffer
                .as_ref()
                .is_none_or(|(start, b)| c.index < *start || c.index >= start + b.times.len())
            {
                drop(c.buffer.take());
                let axes = netcdf::axes(path)?;
                let frame = axes.iter().try_fold(1usize, |size, a| {
                    size.checked_mul(
                        c.selection
                            .axes
                            .get(&a.name)
                            .map_or(a.values.len(), |r| r.len()),
                    )
                    .context("grid size overflow")
                })?;
                let frames = (1_048_576 / ids.len().max(1) / frame.max(1)).max(1);
                let end = c.times.len().min(c.index.saturating_add(frames));
                c.buffer = Some((
                    c.index,
                    netcdf::read_context_window(path, &c.selection, c.index..end)?,
                ));
            }
            let (start, block) = c.buffer.as_ref().unwrap();
            let frame = block.frame_size();
            let index = c.index - start;
            let native = Block {
                times: vec![c.times[c.index].clone()],
                axes: block.axes.clone(),
                values: block.values[index * frame..(index + 1) * frame].to_vec(),
            };
            c.index += 1;
            c.load_labels()?;
            let last = c.path.is_none();
            emit(&c.dataset, native, last)?;
        }
        Ok(())
    }
}

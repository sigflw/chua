//! Command-line access to the same temporal analysis used by Rust callers.
use super::{Location, parse_axis};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, FixedOffset, NaiveTime};
use chua::{
    analysis::{
        TemporalMethod, TemporalOptions, TimeInterval, TimestampPosition, visit_normalized,
    },
    store::{Collection, DayLabel, ObservationDay, Selection, Timezone},
};
use clap::Args;
use std::{
    collections::BTreeMap,
    io::{BufWriter, Write},
    ops::Range,
    path::PathBuf,
};

#[derive(Args)]
pub(super) struct Normalize {
    #[command(flatten)]
    location: Location,
    /// Repeat for related fragments of one logical series, such as forecast origins.
    #[arg(long, required = true)]
    dataset: Vec<String>,
    #[arg(long)]
    method: TemporalMethod,
    /// Start boundary of output bins, with an explicit UTC offset.
    #[arg(long)]
    start: DateTime<FixedOffset>,
    /// End boundary of output bins, with an explicit UTC offset.
    #[arg(long)]
    end: DateTime<FixedOffset>,
    /// Fixed elapsed step, e.g. 15m, 1h or 1d (86400 seconds).
    #[arg(long, default_value="1h",value_parser=parse_duration)]
    step: Duration,
    #[arg(long, default_value = "UTC")]
    timezone: Timezone,
    #[arg(long)]
    units: Option<String>,
    /// Source interval duration or forward hold for an instantaneous rate.
    #[arg(long,value_parser=parse_duration)]
    source_step: Option<Duration>,
    #[arg(long)]
    timestamp_position: Option<TimestampPosition>,
    #[arg(long,value_parser=parse_axis)]
    axis: Vec<(String, Range<usize>)>,
    #[arg(long,requires_all=["observation_day_start","observation_day_label"])]
    observation_day_timezone: Option<Timezone>,
    #[arg(long,requires_all=["observation_day_timezone","observation_day_label"])]
    observation_day_start: Option<NaiveTime>,
    #[arg(long,value_parser=["start","end"],requires_all=["observation_day_timezone","observation_day_start"])]
    observation_day_label: Option<String>,
    /// CSV destination; omit to write to stdout. Existing files are not replaced.
    #[arg(long)]
    output: Option<PathBuf>,
}
fn parse_duration(s: &str) -> std::result::Result<Duration, String> {
    let (number, scale) = if let Some(n) = s.strip_suffix('s') {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86400)
    } else {
        return Err("use a positive fixed duration such as 15m, 1h or 1d".into());
    };
    let seconds = number
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(scale))
        .ok_or("duration must be positive and within range")?;
    Duration::try_seconds(seconds).ok_or_else(|| "duration exceeds supported range".into())
}
impl Normalize {
    pub(super) fn run(self) -> Result<()> {
        let mut options = TemporalOptions::new(
            TimeInterval {
                start: self.start,
                end: self.end,
            },
            self.method,
        );
        options.step = self.step;
        options.target_timezone = self.timezone;
        options.output_units = self.units;
        options.source_step = self.source_step;
        options.timestamp_position = self.timestamp_position;
        if let Some(timezone) = self.observation_day_timezone {
            options.observation_day = Some(ObservationDay {
                timezone,
                start: self
                    .observation_day_start
                    .context("missing observation-day start")?,
                label: if self.observation_day_label.as_deref() == Some("start") {
                    DayLabel::StartDate
                } else {
                    DayLabel::EndDate
                },
            });
        }
        let mut axes = BTreeMap::new();
        for (name, range) in self.axis {
            ensure!(
                axes.insert(name, range).is_none(),
                "duplicate selection axis"
            );
        }
        let selection = Selection {
            axes,
            ..Default::default()
        };
        let collection = Collection::open(&self.location.collection)?;
        let mut destination = if let Some(path) = self.output {
            ensure!(
                path.extension()
                    .is_none_or(|ext| ext != "nc" && ext != "sqlite"),
                "CSV output needs a CSV destination"
            );
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            let parent = parent.canonicalize()?;
            ensure!(
                !parent.starts_with(collection.root().canonicalize()?),
                "normalized output must be outside the source collection"
            );
            ensure!(!path.exists(), "output already exists");
            Some((path, tempfile::NamedTempFile::new_in(parent)?))
        } else {
            None
        };
        let output: Box<dyn Write + '_> = if let Some((_, file)) = &mut destination {
            Box::new(BufWriter::new(file.as_file_mut()))
        } else {
            Box::new(std::io::stdout().lock())
        };
        let mut writer = csv::Writer::from_writer(output);
        let mut header = false;
        visit_normalized(&collection, &self.dataset, &selection, &options, |block| {
            if !header {
                for axis in &block.axes {
                    ensure!(
                        !["time_start", "time_end", "value", "units"].contains(&axis.name.as_str()),
                        "axis name {:?} conflicts with normalized CSV columns",
                        axis.name
                    );
                }
                let columns = std::iter::once("time_start")
                    .chain(std::iter::once("time_end"))
                    .chain(block.axes.iter().map(|a| a.name.as_str()))
                    .chain(["value", "units"]);
                writer.write_record(columns)?;
                header = true;
            }
            block.write_csv(&mut writer)
        })?;
        writer.flush()?;
        drop(writer);
        if let Some((path, file)) = destination {
            file.persist_noclobber(path)?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durations_are_positive_fixed_elapsed_steps() {
        assert_eq!(parse_duration("15m").unwrap(), Duration::minutes(15));
        assert_eq!(parse_duration("1d").unwrap(), Duration::seconds(86400));
        for bad in ["0h", "-1h", "1month", "h", "1.5h", "999999999999999999d"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}

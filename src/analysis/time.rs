//! The single conversion path from native source labels to aligned instants.
use crate::store::{
    Axis, Block, Dataset, DayLabel, ObservationDay, TimeBasis, Timezone,
    time::{parse_date, parse_local, parse_offset},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, FixedOffset, LocalResult, NaiveDateTime, TimeZone, Utc};

#[derive(Clone, Debug, PartialEq)]
pub struct TimeInterval {
    pub start: DateTime<FixedOffset>,
    pub end: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AlignedTime {
    Instant {
        at: DateTime<FixedOffset>,
        interval: Option<TimeInterval>,
    },
    CalendarDay {
        interval: TimeInterval,
    },
}

/// Inclusive instant bounds. Interval observations are selected by overlap.
/// DateTime's offset is the bounds' timezone authority, independent of the source.
#[derive(Clone, Debug, Default)]
pub struct TimeSelection {
    pub start: Option<DateTime<FixedOffset>>,
    pub end: Option<DateTime<FixedOffset>>,
}

#[derive(Clone, Debug)]
pub struct AlignmentOptions {
    pub target_timezone: Timezone,
    /// Required for date-only sources whose observation day is not declared.
    /// Cannot override a day already declared by the source dataset.
    pub observation_day: Option<ObservationDay>,
    pub selection: TimeSelection,
}
impl AlignmentOptions {
    pub fn new(target_timezone: Timezone) -> Self {
        Self {
            target_timezone,
            observation_day: None,
            selection: TimeSelection::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AlignedBlock {
    /// Native source metadata; interpretation of output times is in their offsets.
    pub source: Dataset,
    pub source_times: Vec<String>,
    pub times: Vec<AlignedTime>,
    pub axes: Vec<Axis>,
    pub values: Vec<Option<f64>>,
}

/// Resolve native labels into the requested timezone without resampling values.
/// Local clocks use their declared timezone; ambiguous/nonexistent clocks fail.
/// Calendar dates require a complete observation day and produce intervals.
/// Offset-bearing selection bounds use the same resolved instants as the output.
pub fn align_time(
    dataset: &Dataset,
    block: &Block,
    options: &AlignmentOptions,
) -> Result<AlignedBlock> {
    block.validate(&dataset.time_basis)?;
    options.target_timezone.validate()?;
    if let Some(day) = &options.observation_day {
        day.timezone.validate()?;
    }
    ensure!(
        !(dataset.attributes.contains_key("interval_start")
            && dataset.attributes.contains_key("interval_seconds")),
        "source interval has conflicting definitions"
    );
    if let (Some(start), Some(end)) = (&options.selection.start, &options.selection.end) {
        ensure!(start <= end, "aligned selection start is after end");
    }
    let day = match &dataset.time_basis {
        TimeBasis::CalendarDate { observation_day } => {
            ensure!(
                observation_day.is_none() || options.observation_day.is_none(),
                "observation day is already declared in source metadata"
            );
            Some(observation_day.as_ref().or(options.observation_day.as_ref()).context("date-only alignment requires observation-day timezone, boundary and label convention")?)
        }
        _ => {
            ensure!(
                options.observation_day.is_none(),
                "observation-day settings apply only to calendar dates"
            );
            None
        }
    };
    let mut output = AlignedBlock {
        source: dataset.clone(),
        source_times: Vec::new(),
        times: Vec::new(),
        axes: block.axes.clone(),
        values: Vec::new(),
    };
    let frame = block.frame_size();
    for (i, label) in block.times.iter().enumerate() {
        let time = if let Some(day) = day {
            let date = parse_date(label)?;
            let start_date = match day.label {
                DayLabel::StartDate => date,
                DayLabel::EndDate => date
                    .pred_opt()
                    .context("observation day starts outside calendar range")?,
            };
            let next = start_date
                .succ_opt()
                .context("observation day ends outside calendar range")?;
            let start = local_instant(start_date.and_time(day.start), &day.timezone)?;
            let end = local_instant(next.and_time(day.start), &day.timezone)?;
            ensure!(
                start < end,
                "observation day must have positive elapsed duration"
            );
            AlignedTime::CalendarDay {
                interval: interval(start, end, &options.target_timezone)?,
            }
        } else {
            let at = source_instant(label, &dataset.time_basis)?;
            let bounds = if let Some(start) = dataset.attributes.get("interval_start") {
                let start = source_instant(start, &dataset.time_basis)?;
                ensure!(start <= at, "source interval starts after its timestamp");
                Some(interval(start, at, &options.target_timezone)?)
            } else if let Some(seconds) = dataset.attributes.get("interval_seconds") {
                let duration = chrono::Duration::try_seconds(seconds.parse()?)
                    .context("invalid source interval duration")?;
                ensure!(
                    duration > chrono::Duration::zero(),
                    "source interval duration must be positive"
                );
                let (start, end) = match dataset
                    .attributes
                    .get("timestamp_position")
                    .map(String::as_str)
                {
                    Some("interval_start") => (
                        at,
                        at.checked_add_signed(duration)
                            .context("interval end outside timestamp range")?,
                    ),
                    Some("interval_end") => (
                        at.checked_sub_signed(duration)
                            .context("interval start outside timestamp range")?,
                        at,
                    ),
                    _ => bail!(
                        "source interval requires explicit timestamp_position (interval_start or interval_end)"
                    ),
                };
                Some(interval(start, end, &options.target_timezone)?)
            } else {
                None
            };
            AlignedTime::Instant {
                at: in_zone(at, &options.target_timezone)?,
                interval: bounds,
            }
        };
        if selected(&time, &options.selection) {
            output.source_times.push(label.clone());
            output.times.push(time);
            output
                .values
                .extend_from_slice(&block.values[i * frame..(i + 1) * frame]);
        }
    }
    Ok(output)
}

fn source_instant(label: &str, basis: &TimeBasis) -> Result<DateTime<Utc>> {
    match basis {
        TimeBasis::OffsetTimestamps => Ok(parse_offset(label)?.with_timezone(&Utc)),
        TimeBasis::LocalDateTime { timezone } => local_instant(parse_local(label)?, timezone),
        TimeBasis::CalendarDate { .. } => bail!("calendar date has no implicit instant"),
    }
}
fn local_instant(local: NaiveDateTime, zone: &Timezone) -> Result<DateTime<Utc>> {
    zone.validate()?;
    let result = match zone {
        Timezone::FixedOffset(seconds) => FixedOffset::east_opt(*seconds)
            .context("invalid fixed offset")?
            .from_local_datetime(&local)
            .map(|t| t.with_timezone(&Utc)),
        Timezone::Iana(zone) => zone
            .from_local_datetime(&local)
            .map(|t| t.with_timezone(&Utc)),
    };
    match result {
        LocalResult::Single(at) => Ok(at),
        LocalResult::Ambiguous(_, _) => {
            bail!("ambiguous local time {local} in {zone}; an explicit source offset is required")
        }
        LocalResult::None => bail!("nonexistent local time {local} in {zone}"),
    }
}
fn in_zone(at: DateTime<Utc>, zone: &Timezone) -> Result<DateTime<FixedOffset>> {
    Ok(match zone {
        Timezone::FixedOffset(seconds) => {
            at.with_timezone(&FixedOffset::east_opt(*seconds).context("invalid target offset")?)
        }
        Timezone::Iana(zone) => at.with_timezone(zone).fixed_offset(),
    })
}
fn interval(start: DateTime<Utc>, end: DateTime<Utc>, zone: &Timezone) -> Result<TimeInterval> {
    Ok(TimeInterval {
        start: in_zone(start, zone)?,
        end: in_zone(end, zone)?,
    })
}
fn selected(time: &AlignedTime, selection: &TimeSelection) -> bool {
    let point = |at: &DateTime<FixedOffset>| {
        selection.start.is_none_or(|s| *at >= s) && selection.end.is_none_or(|e| *at <= e)
    };
    let bounds = match time {
        AlignedTime::Instant { at, interval: None } => return point(at),
        AlignedTime::Instant {
            interval: Some(bounds),
            ..
        }
        | AlignedTime::CalendarDay { interval: bounds } => bounds,
    };
    if bounds.start == bounds.end {
        return point(&bounds.start);
    }
    selection.start.is_none_or(|start| bounds.end > start)
        && selection.end.is_none_or(|end| bounds.start <= end)
}

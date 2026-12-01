//! Native time declarations. Calendar/wall-clock keys are indexes, not UTC instants.
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Timezone {
    FixedOffset(i32),
    Iana(Tz),
}
impl Timezone {
    pub fn utc() -> Self {
        Self::FixedOffset(0)
    }
    pub fn validate(&self) -> Result<()> {
        if let Self::FixedOffset(seconds) = self {
            ensure!(
                FixedOffset::east_opt(*seconds).is_some(),
                "invalid fixed timezone offset"
            );
        }
        Ok(())
    }
}
impl FromStr for Timezone {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        if matches!(s, "UTC" | "Z") {
            return Ok(Self::utc());
        }
        ensure!(
            s != "-00:00",
            "unknown UTC offset is not a timezone declaration"
        );
        if s.starts_with(['+', '-']) {
            let time = DateTime::parse_from_rfc3339(&format!("2000-01-01T00:00:00{s}"))
                .context("use a fixed offset such as -03:00 or an IANA zone")?;
            return Ok(Self::FixedOffset(time.offset().local_minus_utc()));
        }
        Ok(Self::Iana(
            s.parse()
                .with_context(|| format!("unknown IANA timezone {s:?}"))?,
        ))
    }
}
impl fmt::Display for Timezone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FixedOffset(seconds) => match FixedOffset::east_opt(*seconds) {
                Some(offset) => write!(f, "{offset}"),
                None => write!(f, "invalid offset ({seconds})"),
            },
            Self::Iana(zone) => write!(f, "{zone}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayLabel {
    StartDate,
    EndDate,
}

/// A calendar day's declared local boundary; the end is the next calendar day's
/// boundary, not a fixed number of elapsed hours.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationDay {
    pub timezone: Timezone,
    pub start: NaiveTime,
    pub label: DayLabel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimeBasis {
    OffsetTimestamps,
    #[serde(rename = "local_datetime")]
    LocalDateTime {
        timezone: Timezone,
    },
    CalendarDate {
        observation_day: Option<ObservationDay>,
    },
}
impl TimeBasis {
    pub fn calendar_dates() -> Self {
        Self::CalendarDate {
            observation_day: None,
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Self::OffsetTimestamps => "offset_timestamps",
            Self::LocalDateTime { .. } => "local_datetime",
            Self::CalendarDate { .. } => "calendar_date",
        }
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::LocalDateTime { timezone } => timezone.validate()?,
            Self::CalendarDate {
                observation_day: Some(day),
            } => day.timezone.validate()?,
            _ => {}
        }
        Ok(())
    }
    /// Determine the label's type, requiring an explicit zone for local clocks.
    /// Supplying a second timezone for an offset-bearing label is an error.
    pub fn from_label(label: &str, timezone: Option<&Timezone>) -> Result<Self> {
        if parse_offset(label).is_ok() {
            ensure!(
                timezone.is_none(),
                "timestamp already has an offset; do not also supply a source timezone"
            );
            return Ok(Self::OffsetTimestamps);
        }
        if parse_date(label).is_ok() {
            ensure!(
                timezone.is_none(),
                "date-only observations need a complete observation-day definition, not just a timezone"
            );
            return Ok(Self::calendar_dates());
        }
        parse_local(label)?;
        let timezone=timezone.context("local source timestamp requires an explicit source timezone (use --source-timezone)")?.clone();
        timezone.validate()?;
        Ok(Self::LocalDateTime { timezone })
    }
    /// Index only within this native time basis. Local keys never identify UTC
    /// instants. Conversion to instants belongs to analysis::align_time.
    pub fn key(&self, label: &str) -> Result<i64> {
        self.validate()?;
        match self {
            Self::OffsetTimestamps => parse_offset(label)?
                .timestamp_nanos_opt()
                .context("timestamp outside nanosecond range (1678–2261)"),
            Self::LocalDateTime { .. } => parse_local(label)?
                .and_utc()
                .timestamp_nanos_opt()
                .context("local clock outside nanosecond index range (1678–2261)"),
            Self::CalendarDate { .. } => Ok(i64::from(parse_date(label)?.num_days_from_ce())),
        }
    }
    pub fn keys(&self, labels: &[String]) -> Result<Vec<i64>> {
        labels.iter().map(|t| self.key(t)).collect()
    }
    pub(crate) fn timezone(&self) -> Option<&Timezone> {
        match self {
            Self::LocalDateTime { timezone } => Some(timezone),
            Self::CalendarDate {
                observation_day: Some(day),
            } => Some(&day.timezone),
            _ => None,
        }
    }
}

pub fn parse_offset(label: &str) -> Result<DateTime<FixedOffset>> {
    ensure!(
        !label.ends_with("-00:00") && !label.ends_with("-0000"),
        "unknown UTC offset cannot identify an instant"
    );
    DateTime::parse_from_rfc3339(label)
        .or_else(|_| DateTime::parse_from_str(label, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .with_context(|| format!("expected offset-bearing timestamp, got {label:?}"))
}
pub fn parse_local(label: &str) -> Result<NaiveDateTime> {
    ensure!(
        parse_offset(label).is_err(),
        "local timestamp must take its timezone only from metadata"
    );
    [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|format| NaiveDateTime::parse_from_str(label, format).ok())
    .with_context(|| format!("expected local date-time, got {label:?}"))
}
pub fn parse_date(label: &str) -> Result<NaiveDate> {
    ensure!(
        label.len() == 10,
        "expected calendar date YYYY-MM-DD, got {label:?}"
    );
    Ok(NaiveDate::parse_from_str(label, "%Y-%m-%d")?)
}

pub(crate) fn from_columns(
    kind: String,
    offset: Option<i32>,
    name: Option<String>,
    start: Option<String>,
    label: Option<String>,
) -> Result<TimeBasis> {
    let timezone = match (offset, name) {
        (Some(seconds), None) => Some(Timezone::FixedOffset(seconds)),
        (None, Some(name)) => Some(Timezone::Iana(name.parse()?)),
        (None, None) => None,
        _ => bail!("timezone must have one authority"),
    };
    let basis = match kind.as_str() {
        "offset_timestamps" => {
            ensure!(
                timezone.is_none() && start.is_none() && label.is_none(),
                "offset timestamps cannot carry a metadata timezone"
            );
            TimeBasis::OffsetTimestamps
        }
        "local_datetime" => {
            ensure!(
                start.is_none() && label.is_none(),
                "local timestamps cannot carry calendar-day boundaries"
            );
            TimeBasis::LocalDateTime {
                timezone: timezone.context("local time has no timezone")?,
            }
        }
        "calendar_date" => TimeBasis::CalendarDate {
            observation_day: match (timezone, start, label) {
                (None, None, None) => None,
                (Some(timezone), Some(start), Some(label)) => Some(ObservationDay {
                    timezone,
                    start: start.parse()?,
                    label: match label.as_str() {
                        "start_date" => DayLabel::StartDate,
                        "end_date" => DayLabel::EndDate,
                        _ => bail!("invalid day label"),
                    },
                }),
                _ => bail!("incomplete observation-day definition"),
            },
        },
        _ => bail!("unknown native time kind {kind:?}"),
    };
    basis.validate()?;
    Ok(basis)
}

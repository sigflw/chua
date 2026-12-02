use crate::acquisition::DateRange;
use anyhow::{Context, Result};
use chrono::{Days, NaiveDate};
pub(crate) fn windows(range: DateRange, days: u64) -> Vec<DateRange> {
    let mut ranges = Vec::new();
    let mut start = range.start;
    while start <= range.end {
        let end = start
            .checked_add_days(Days::new(days - 1))
            .unwrap_or(range.end)
            .min(range.end);
        ranges.push(DateRange { start, end });
        let Some(next) = end.succ_opt() else { break };
        start = next;
    }
    ranges
}
pub(crate) fn in_range(time: &str, range: DateRange) -> Result<bool> {
    Ok(range.contains(NaiveDate::parse_from_str(
        time.get(..10).context("short source time")?,
        "%Y-%m-%d",
    )?))
}

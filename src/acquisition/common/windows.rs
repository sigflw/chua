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

/// Visit each requested station/window/product in provider order. Pass a
/// source error to the caller so legacy and bulk callers can choose policy.
pub(crate) fn station_products<P: Copy>(
    request: &crate::acquisition::Request,
    days: u64,
    products: &[(Option<&str>, P)],
    mut read: impl FnMut(&str, DateRange, P) -> Result<Vec<crate::acquisition::Batch>>,
    mut visit: impl FnMut(
        &str,
        Option<&str>,
        DateRange,
        Result<Vec<crate::acquisition::Batch>>,
    ) -> Result<()>,
) -> Result<()> {
    let ranges = windows(request.range, days);
    for station in &request.stations {
        for &range in &ranges {
            for &(variable, product) in products {
                if variable.is_some_and(|v| {
                    !request.variables.is_empty() && !request.variables.iter().any(|s| s == v)
                }) {
                    continue;
                }
                visit(station, variable, range, read(station, range, product))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{
        AcquisitionOptions, ErrorPolicy, Report, Request, Source, bulk::Intake,
    };
    use crate::store::Collection;
    #[test]
    fn middle_window_product_failure_obeys_stop_and_continue() -> Result<()> {
        let mut request = Request::new(
            Source::Bndmet,
            DateRange::new("2024-01-01".parse()?, "2024-03-01".parse()?)?,
        );
        request.stations = vec!["A001".into()];
        let products = [(Some("rain"), false), (Some("wind_speed"), true)];
        for policy in [ErrorPolicy::Continue, ErrorPolicy::Stop] {
            std::fs::create_dir_all("runs")?;
            let directory = tempfile::tempdir_in("runs")?;
            let options = AcquisitionOptions {
                on_error: policy,
                ..Default::default()
            };
            let mut collection = Collection::create(directory.path().join("output"))?;
            let mut intake = Intake {
                collection: &mut collection,
                options: &options,
                request: &request,
                report: Report::default(),
                downloads: directory.path(),
            };
            let mut calls = 0;
            let result = station_products(
                &request,
                30,
                &products,
                |_, range, wind| {
                    calls += 1;
                    anyhow::ensure!(
                        !(wind && range.start.to_string() == "2024-01-31"),
                        "bad wind response"
                    );
                    Ok(vec![])
                },
                |s, v, r, batches| intake.window(s, v, r, batches),
            );
            if policy == ErrorPolicy::Stop {
                assert!(result.is_err());
                assert_eq!(calls, 4);
            } else {
                result?;
                assert_eq!(calls, 6);
                let issue = &intake.report.issues[3];
                assert_eq!(
                    issue.outcome,
                    crate::acquisition::AcquisitionOutcome::Failed
                );
                assert_eq!(issue.station.as_deref(), Some("A001"));
                assert_eq!(issue.variable.as_deref(), Some("wind_speed"));
                assert_eq!(issue.start, "2024-01-31");
            }
        }
        Ok(())
    }
}

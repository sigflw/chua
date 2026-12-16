use crate::acquisition::common::http::{ProviderError, read_response, send};
use crate::acquisition::common::windows::in_range;
use crate::acquisition::{Batch, DateRange, SeriesBuilder};
use anyhow::{Context, Result};
use chrono::Datelike;
use serde::Deserialize;
use std::fs::File;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};
#[derive(Deserialize)]
struct OnsRow {
    id_reservatorio: String,
    din_instante: String,
    val_vazaoafluente: String,
    val_vazaodefluente: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnsRecordPolicy {
    #[default]
    Strict,
    /// Preserve every native record in nonoverlapping fragments. Malformed and
    /// nonfinite numbers become missing with diagnostics for downstream review.
    Review,
}
pub struct ParsedOns {
    pub batches: Vec<Batch>,
    pub invalid_measurements: Vec<crate::acquisition::InvalidMeasurement>,
}
pub fn parse(
    bytes: impl Read,
    reservoirs: &BTreeSet<String>,
    range: DateRange,
) -> Result<Vec<Batch>> {
    Ok(parse_with_policy(bytes, reservoirs, range, OnsRecordPolicy::Strict)?.batches)
}
pub fn parse_with_policy(
    bytes: impl Read,
    reservoirs: &BTreeSet<String>,
    range: DateRange,
    policy: OnsRecordPolicy,
) -> Result<ParsedOns> {
    use chrono::TimeZone;
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .trim(csv::Trim::All)
        .from_reader(bytes);
    for required in [
        "id_reservatorio",
        "din_instante",
        "val_vazaoafluente",
        "val_vazaodefluente",
    ] {
        anyhow::ensure!(
            csv.headers()?.iter().any(|name| name == required),
            "ONS CSV is missing {required}"
        );
    }
    let timezone: crate::store::Timezone = "America/Sao_Paulo".parse()?;
    let mut builders = BTreeMap::<String, Vec<SeriesBuilder>>::new();
    let mut invalid_measurements = Vec::new();
    for row in csv.deserialize::<OnsRow>() {
        let row = row?;
        if !reservoirs.is_empty() && !reservoirs.contains(&row.id_reservatorio)
            || !in_range(&row.din_instante, range)?
        {
            continue;
        }
        for (variable, raw) in [
            ("discharge_inflow", row.val_vazaoafluente),
            ("discharge_outflow", row.val_vazaodefluente),
        ] {
            let value = if raw.is_empty() {
                None
            } else {
                match raw.parse::<f64>() {
                    Ok(value) if value.is_finite() => Some(value),
                    _ if policy == OnsRecordPolicy::Review => {
                        let local = crate::store::time::parse_local(&row.din_instante)?;
                        let at = chrono_tz::America::Sao_Paulo
                            .from_local_datetime(&local)
                            .single()
                            .context("ambiguous or nonexistent ONS source time")?
                            .fixed_offset();
                        invalid_measurements.push(crate::acquisition::InvalidMeasurement {
                            station: row.id_reservatorio.clone(),
                            variable: variable.into(),
                            at,
                        });
                        None
                    }
                    _ => anyhow::bail!("invalid ONS {variable} measurement"),
                }
            };
            let key = format!("ons/hourly/{}/{variable}", row.id_reservatorio);
            let new_builder = || {
                SeriesBuilder::new(
                    &key,
                    "ons",
                    "hourly",
                    &row.id_reservatorio,
                    variable,
                    "m3/s",
                    "as_published",
                    crate::store::TimeBasis::LocalDateTime {
                        timezone: timezone.clone(),
                    },
                )
                .with_cadence(3600)
            };
            let fragments = builders
                .entry(key.clone())
                .or_insert_with(|| vec![new_builder()]);
            let mut target = 0;
            if policy == OnsRecordPolicy::Review {
                while target < fragments.len()
                    && fragments[target].contains_time(&row.din_instante)?
                {
                    target += 1;
                }
                if target == fragments.len() {
                    fragments.push(new_builder());
                }
            }
            fragments[target].push(&row.din_instante, value)?;
        }
    }
    let mut batches = Vec::new();
    for fragments in builders.into_values() {
        let multiple = fragments.len() > 1;
        for (index, mut builder) in fragments.into_iter().enumerate() {
            if multiple {
                builder
                    .dataset
                    .id
                    .push_str(&format!("/fragment{}", index + 1));
            }
            batches.push(builder.finish()?);
        }
    }
    Ok(ParsedOns {
        batches,
        invalid_measurements,
    })
}
pub(crate) fn import_native_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    options: &crate::acquisition::NativeOptions<'_>,
) -> Result<ParsedOns> {
    validate(request)?;
    parse_with_policy(
        File::open(path)?,
        &request.stations.iter().cloned().collect(),
        request.range,
        options.ons_record_policy,
    )
}

pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    for batch in parse(
        File::open(path)?,
        &request.stations.iter().cloned().collect(),
        request.range,
    )? {
        emit(batch)?;
    }

    Ok(Vec::new())
}

pub(crate) fn fetch(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    crate::acquisition::native::collect_fetch(
        request,
        path,
        emit,
        std::time::Duration::from_secs(60),
    )
}

pub(crate) const ONS: &str = "https://ons-aws-prod-opendata.s3.amazonaws.com/dataset/dados_hidrologicos_ho/DADOS_HIDROLOGICOS_HO";
pub(crate) fn download_at(
    client: &reqwest::blocking::Client,
    url: &str,
) -> Result<Vec<u8>, ProviderError> {
    read_response(send(client.get(url))?, 64 * 1024 * 1024)
}
pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    request.reject_source_timezone()?;
    request.variables(&["discharge_inflow", "discharge_outflow"])
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    use crate::acquisition::native::{failure, native_source};
    use crate::acquisition::{SourceKind, StreamFailure};
    let crate::acquisition::native::NativeRoute {
        request,
        options,
        scratch,
        client,
        endpoints,
        sink,
        ..
    } = route;
    validate(request).map_err(|e| failure(StreamFailure::Invalid, e))?;
    let mut month = request.range.start.with_day(1).unwrap();
    let mut last = None;
    while month <= request.range.end {
        options.pace(last)?;
        let identity = format!("DADOS_HIDROLOGICOS_HO_{}.csv", month.format("%Y_%m"));
        let bytes = download_at(
            client,
            &format!("{}_{}.csv", endpoints.ons, month.format("%Y_%m")),
        )?;
        last = Some(std::time::Instant::now());
        let parsed = parse_with_policy(
            bytes.as_slice(),
            &request.stations.iter().cloned().collect(),
            request.range,
            options.ons_record_policy,
        )
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
        let mut source = native_source(
            request,
            DateRange {
                start: month,
                end: month
                    .checked_add_months(chrono::Months::new(1))
                    .context("month overflow")
                    .map_err(|e| failure(StreamFailure::Invalid, e))?
                    - chrono::Duration::days(1),
            },
            identity,
            SourceKind::Data,
            &bytes,
            None,
            parsed.batches,
        )?;
        source.invalid_measurements = parsed.invalid_measurements;
        source
            .source_artifacts
            .push(crate::acquisition::SourceArtifact::from_bytes(
                &bytes, scratch, options,
            )?);
        sink(source)?;
        month = month
            .checked_add_months(chrono::Months::new(1))
            .context("month overflow")
            .map_err(|e| failure(StreamFailure::Invalid, e))?;
    }
    Ok(())
}

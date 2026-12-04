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
pub fn parse(
    bytes: impl Read,
    reservoirs: &BTreeSet<String>,
    range: DateRange,
) -> Result<Vec<Batch>> {
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let mut builders = BTreeMap::new();
    let timezone: crate::store::Timezone = "America/Sao_Paulo".parse()?;
    for row in csv.deserialize::<OnsRow>() {
        let row = row?;
        if !reservoirs.is_empty() && !reservoirs.contains(&row.id_reservatorio) {
            continue;
        }
        if !in_range(&row.din_instante, range)? {
            continue;
        }
        for (variable, raw) in [
            ("inflow", row.val_vazaoafluente),
            ("outflow", row.val_vazaodefluente),
        ] {
            let value = if raw.is_empty() {
                None
            } else {
                Some(raw.parse::<f64>().context("invalid ONS flow")?)
            };
            let key = format!("ons/hourly/{}/{variable}", row.id_reservatorio);
            let builder = builders.entry(key.clone()).or_insert_with(|| {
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
            });
            // Source 23:59 labels, negative measurements and fractional values stay intact.
            builder.push(&row.din_instante, value)?;
        }
    }
    builders.into_values().map(SeriesBuilder::finish).collect()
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
    crate::acquisition::native::collect_fetch(request, path, emit)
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
    request.variables(&["inflow", "outflow"])
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    use crate::acquisition::native::{failure, native_source};
    use crate::acquisition::{SourceKind, StreamFailure};
    let crate::acquisition::native::NativeRoute {
        request,
        options,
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
        let batches = parse(
            bytes.as_slice(),
            &request.stations.iter().cloned().collect(),
            request.range,
        )
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
        sink(native_source(
            request,
            request.range,
            identity,
            SourceKind::Data,
            &bytes,
            None,
            batches,
        )?)?;
        month = month
            .checked_add_months(chrono::Months::new(1))
            .context("month overflow")
            .map_err(|e| failure(StreamFailure::Invalid, e))?;
    }
    Ok(())
}

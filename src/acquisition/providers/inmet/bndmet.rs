use crate::acquisition::options::StationOption;
pub(crate) const STATION_OPTIONS: &[StationOption] = &[StationOption::Cadence];
use crate::acquisition::common::windows::in_range;
use crate::acquisition::common::{
    http::{ProviderError, credential, read_response, send},
    windows::station_products,
};
use crate::acquisition::{Batch, DateRange, SeriesBuilder};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use chrono::{DateTime, NaiveDateTime};
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
pub enum BndmetProduct {
    Rain,
    Speed,
    Direction,
}
impl BndmetProduct {
    pub fn code(self) -> &'static str {
        match self {
            Self::Rain => "I175",
            Self::Speed => "I111",
            Self::Direction => "I113",
        }
    }
    pub fn variable(self) -> &'static str {
        match self {
            Self::Rain => "precipitation",
            Self::Speed => "wind_speed",
            Self::Direction => "wind_direction",
        }
    }
}
pub fn parse(
    bytes: &[u8],
    station: &str,
    product: BndmetProduct,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<Vec<Batch>> {
    parse_impl(bytes, station, product, range, source_timezone, false)
}
/// Interpret the supplied zone only for unzoned labels, retaining explicit
/// offsets and splitting time kinds into distinct native fragments.
pub fn parse_with_timezone_default(
    bytes: &[u8],
    station: &str,
    product: BndmetProduct,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<Vec<Batch>> {
    parse_impl(bytes, station, product, range, source_timezone, true)
}
fn parse_impl(
    bytes: &[u8],
    station: &str,
    product: BndmetProduct,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
    timezone_is_default: bool,
) -> Result<Vec<Batch>> {
    let payload: Value = serde_json::from_slice(bytes)?;
    let rows = payload
        .as_array()
        .or_else(|| payload.get("data")?.as_array())
        .or_else(|| payload.pointer("/data/data")?.as_array())
        .context("unexpected BNDMET schema")?;
    let variable = product.variable();
    let mut builders = std::collections::BTreeMap::<bool, SeriesBuilder>::new();
    for row in rows {
        let (at, raw) = if let Some(pair) = row.as_array() {
            ensure!(pair.len() >= 2, "short BNDMET pair");
            (&pair[0], &pair[1])
        } else {
            if let Some(code) = row.get("codigo").or_else(|| row.get("station_code")) {
                ensure!(
                    code.as_str()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case(station)),
                    "BNDMET returned a different station"
                );
            }
            let at = [
                "timestamp",
                "time",
                "datetime",
                "observed_at",
                "dataHora",
                "date",
            ]
            .iter()
            .find_map(|k| row.get(k).filter(|v| !v.is_null()))
            .context("BNDMET timestamp missing")?;
            let raw = row
                .get("value")
                .or_else(|| {
                    matches!(product, BndmetProduct::Rain)
                        .then(|| row.get("chuva").or_else(|| row.get("rain")))
                        .flatten()
                })
                .context("BNDMET measurement missing")?;
            (at, raw)
        };
        let time = if let Some(s) = at.as_str() {
            if NaiveDateTime::parse_from_str(s, "%d/%m/%Y %H:%M").is_ok() {
                NaiveDateTime::parse_from_str(s, "%d/%m/%Y %H:%M")?
                    .format("%Y-%m-%dT%H:%M")
                    .to_string()
            } else {
                s.to_owned()
            }
        } else {
            DateTime::from_timestamp_millis(at.as_i64().context("invalid BNDMET timestamp")?)
                .context("BNDMET timestamp out of range")?
                .to_rfc3339()
        };
        if !(if timezone_is_default {
            crate::acquisition::common::series::in_default_zone_range(
                &time,
                range,
                source_timezone,
            )?
        } else {
            in_range(&time, range)?
        }) {
            continue;
        }
        let value = if raw.is_null() || raw.as_str().is_some_and(|s| matches!(s.trim(), "" | "-")) {
            None
        } else {
            Some(
                raw.as_f64()
                    .or_else(|| raw.as_str()?.trim().parse().ok())
                    .context("invalid BNDMET value")?,
            )
        };
        let aware = crate::store::time::parse_offset(&time).is_ok();
        let zone = if aware && timezone_is_default {
            None
        } else {
            source_timezone
        };
        let basis = crate::store::TimeBasis::from_label(&time, zone)?;
        let builder = builders.entry(aware).or_insert_with(|| {
            SeriesBuilder::new(
                &format!(
                    "inmet/bndmet/{station}/{variable}/{}",
                    if aware { "offset" } else { "local" }
                ),
                "inmet",
                "bndmet",
                station,
                variable,
                match product {
                    BndmetProduct::Rain => "mm",
                    BndmetProduct::Speed => "m/s",
                    BndmetProduct::Direction => "degree",
                },
                "as_published",
                basis,
            )
        });
        builder.push(&time, value)?;
    }
    let mixed = builders
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        > 1;
    builders
        .into_values()
        .map(|mut builder| {
            if !mixed {
                builder.dataset.id = builder.dataset.id.rsplit_once('/').unwrap().0.to_owned();
            }
            builder.finish()
        })
        .collect()
}

pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    ensure!(
        request.variables.len() == 1,
        "BNDMET file import requires one variable"
    );
    let product = match request.variables[0].as_str() {
        "precipitation" => BndmetProduct::Rain,
        "wind_speed" => BndmetProduct::Speed,
        "wind_direction" => BndmetProduct::Direction,
        _ => unreachable!(),
    };
    for batch in parse(
        &std::fs::read(path)?,
        request.station()?,
        product,
        request.range,
        request.source_timezone.as_ref(),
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

pub(crate) fn bulk(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    file: Option<&std::path::Path>,
) -> Result<()> {
    let request = intake.request;
    validate(request)?;
    if let Some(file) = file {
        let station = request.station()?;
        ensure!(
            request.variables.len() == 1,
            "BNDMET file import requires one variable"
        );
        let variable = Some(request.variables[0].as_str());
        return intake.variable_unit(Some(station), variable, request.range, |emit| {
            import_file(request, file, emit).map(|_| ())
        });
    }
    visit_windows(request, |station, variable, range, result| {
        intake.window(station, variable, range, result)
    })
}

fn visit_windows(
    request: &crate::acquisition::Request,
    visit: impl FnMut(&str, Option<&str>, DateRange, Result<Vec<Batch>>) -> Result<()>,
) -> Result<()> {
    ensure!(
        !request.stations.is_empty(),
        "BNDMET requires explicit stations"
    );
    let client = crate::acquisition::common::http::client(10, 60, false)?;
    let key = credential("INMET_API_KEY", "")?;
    let products = [
        BndmetProduct::Rain,
        BndmetProduct::Speed,
        BndmetProduct::Direction,
    ]
    .map(|product| (Some(product.variable()), product));
    station_products(
        request,
        30,
        &products,
        |code, range, product| {
            let bytes = download_at(
                &client,
                BNDMET,
                &key,
                code,
                product.code(),
                range.start,
                range.end,
            )?;
            parse(
                &bytes,
                code,
                product,
                range,
                request.source_timezone.as_ref(),
            )
        },
        visit,
    )
}

pub(crate) const BNDMET: &str = "https://api-bndmet.decea.mil.br/v1/estacoes";
pub(crate) fn download_at(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    key: &reqwest::header::HeaderValue,
    station: &str,
    product: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<u8>, ProviderError> {
    let url = format!("{endpoint}/{station}/fenomenos/{product}");
    let query = [
        ("dataInicio", start.to_string()),
        ("dataFinal", end.to_string()),
    ];
    read_response(
        send(
            client
                .get(url)
                .query(&query)
                .header("x-api-key", key.clone())
                .header("accept", "application/json"),
        )?,
        8 * 1024 * 1024,
    )
}
pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    request.variables(&["precipitation", "wind_speed", "wind_direction"])
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    use crate::acquisition::native::{check_valid, failure, header, native_source};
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
    check_valid(
        !request.stations.is_empty(),
        "BNDMET requires explicit stations",
    )?;
    let key = header(options.inmet_api_key, "INMET_API_KEY", "")?;
    let mut last = None;
    for station in &request.stations {
        for range in
            crate::acquisition::common::windows::windows(request.range, options.window_days.into())
        {
            for product in [
                BndmetProduct::Rain,
                BndmetProduct::Speed,
                BndmetProduct::Direction,
            ] {
                if !request.variables.is_empty()
                    && !request.variables.iter().any(|v| v == product.variable())
                {
                    continue;
                }
                options.pace(last)?;
                let bytes = download_at(
                    client,
                    &endpoints.bndmet,
                    &key,
                    station,
                    product.code(),
                    range.start,
                    range.end,
                )?;
                last = Some(std::time::Instant::now());
                let parse = if options.source_timezone_is_default {
                    parse_with_timezone_default
                } else {
                    parse
                };
                let batches = parse(
                    &bytes,
                    station,
                    product,
                    range,
                    request.source_timezone.as_ref(),
                )
                .map_err(|e| failure(StreamFailure::Invalid, e))?;
                let mut source = native_source(
                    request,
                    range,
                    format!("{station}/{}/{}-{}", product.code(), range.start, range.end),
                    SourceKind::Data,
                    &bytes,
                    None,
                    batches,
                )?;
                source
                    .source_artifacts
                    .push(crate::acquisition::SourceArtifact::from_bytes(
                        &bytes, scratch, options,
                    )?);
                sink(source)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn import_native_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    options: &crate::acquisition::NativeOptions<'_>,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    ensure!(
        request.variables.len() == 1,
        "BNDMET file import requires one variable"
    );
    let product = match request.variables[0].as_str() {
        "precipitation" => BndmetProduct::Rain,
        "wind_speed" => BndmetProduct::Speed,
        "wind_direction" => BndmetProduct::Direction,
        _ => unreachable!(),
    };
    let parse = if options.source_timezone_is_default {
        parse_with_timezone_default
    } else {
        parse
    };
    for batch in parse(
        &std::fs::read(path)?,
        request.station()?,
        product,
        request.range,
        request.source_timezone.as_ref(),
    )? {
        emit(batch)?;
    }
    Ok(vec![])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::common::http::{
        client,
        test_support::{response, server},
    };
    #[test]
    fn request_keeps_product_dates_and_api_key_on_the_source_request() {
        let (url, worker) = server(vec![response("200 OK", &[], b"[]")]);
        let mut key = reqwest::header::HeaderValue::from_static("sample");
        key.set_sensitive(true);
        download_at(
            &client(2, 5, false).unwrap(),
            &url,
            &key,
            "A001",
            "I175",
            "2026-10-01".parse().unwrap(),
            "2026-10-02".parse().unwrap(),
        )
        .unwrap();
        let request = &worker.join().unwrap()[0];
        assert!(
            request[0].contains("/A001/fenomenos/I175?dataInicio=2026-10-01&dataFinal=2026-10-02")
        );
        assert!(
            request
                .iter()
                .any(|s| s.eq_ignore_ascii_case("x-api-key: sample"))
        );
    }
}

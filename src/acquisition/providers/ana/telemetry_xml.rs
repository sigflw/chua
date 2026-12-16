use crate::acquisition::options::StationOption;
pub(crate) const STATION_OPTIONS: &[StationOption] = &[StationOption::Cadence];
use crate::acquisition::common::windows::in_range;
use crate::acquisition::common::{
    http::{ProviderError, read_response, send},
    windows::station_products,
};
use crate::acquisition::{Batch, DateRange, SeriesBuilder};
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use std::collections::BTreeMap;
use std::time::Duration;
pub fn parse(
    bytes: &[u8],
    station: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<Vec<Batch>> {
    parse_with_options(bytes, station, range, source_timezone, false, false)
}
/// Interpret the supplied zone only for unzoned labels, retaining explicit
/// offsets and splitting time kinds into distinct native fragments.
pub fn parse_with_timezone_default(
    bytes: &[u8],
    station: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
) -> Result<Vec<Batch>> {
    parse_with_options(bytes, station, range, source_timezone, true, false)
}
pub fn parse_with_options(
    bytes: &[u8],
    station: &str,
    range: DateRange,
    source_timezone: Option<&crate::store::Timezone>,
    timezone_is_default: bool,
    invalid_measurements_as_missing: bool,
) -> Result<Vec<Batch>> {
    let document = roxmltree::Document::parse(std::str::from_utf8(bytes)?)?;
    let mut builders = BTreeMap::new();
    let mut recognized = ["DataTable", "NewDataSet", "DocumentElement"]
        .contains(&document.root_element().tag_name().name());
    for node in document.descendants().filter(|n| n.is_element()) {
        if node.has_tag_name("Fault") {
            bail!("ANA returned a SOAP fault");
        }
        if !node.has_tag_name("DadosHidrometereologicos") {
            continue;
        }
        recognized = true;
        let field = |name| {
            node.children()
                .find(|n| n.has_tag_name(name))
                .and_then(|n| n.text())
        };
        if field("CodEstacao")
            .is_none_or(|s| s.trim().trim_start_matches('0') != station.trim_start_matches('0'))
        {
            continue;
        }
        let time = field("DataHora")
            .context("ANA XML record has no timestamp")?
            .trim();
        if !(if timezone_is_default {
            crate::acquisition::common::series::in_default_zone_range(time, range, source_timezone)?
        } else {
            in_range(time, range)?
        }) {
            continue;
        }
        let aware = crate::store::time::parse_offset(time).is_ok();
        let zone = if aware && timezone_is_default {
            None
        } else {
            source_timezone
        };
        let basis = crate::store::TimeBasis::from_label(time, zone)?;
        for (field_name, variable, unit) in [
            ("Chuva", "precipitation", "mm"),
            ("Nivel", "water_level", "cm"),
            ("Vazao", "discharge", "m3/s"),
        ] {
            let raw = field(field_name).unwrap_or("").trim();
            let value = if raw.is_empty() || raw == "-" {
                None
            } else {
                match raw.replace(',', ".").parse::<f64>() {
                    Ok(value) if value.is_finite() => Some(value),
                    _ if invalid_measurements_as_missing => None,
                    _ => bail!("invalid ANA {field_name}"),
                }
            };
            let builder = builders.entry((variable, aware)).or_insert_with(|| {
                SeriesBuilder::new(
                    &format!(
                        "ana/telemetry-xml/{station}/{variable}/{}",
                        if aware { "offset" } else { "local" }
                    ),
                    "ana",
                    "telemetry-xml",
                    station,
                    variable,
                    unit,
                    "as_published",
                    basis.clone(),
                )
            });
            builder.push(time, value)?;
        }
    }
    ensure!(recognized, "unexpected ANA XML root");
    let mixed = builders
        .keys()
        .map(|key| key.1)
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
    for batch in parse(
        &std::fs::read(path)?,
        request.station()?,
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
        std::time::Duration::from_secs(120),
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
        let variable = None;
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
        "ANA XML requires explicit stations"
    );
    let client = crate::acquisition::common::http::client(10, 120, true)?;
    station_products(
        request,
        30,
        &[(None, ())],
        |code, range, ()| {
            let bytes = download_at(
                &client,
                ANA,
                code,
                range.start,
                range.end,
                Duration::from_secs(120),
            )?;
            parse(&bytes, code, range, request.source_timezone.as_ref())
        },
        visit,
    )
}

pub(crate) const ANA: &str =
    "https://telemetriaws1.ana.gov.br/serviceana.asmx/DadosHidrometeorologicos";
const MAX_GRIB: u64 = 32 * 1024 * 1024;
pub(crate) fn download_at(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    station: &str,
    start: NaiveDate,
    end: NaiveDate,
    timeout: Duration,
) -> Result<Vec<u8>, ProviderError> {
    let query = [
        ("codEstacao", station.to_string()),
        ("dataInicio", start.format("%d/%m/%Y").to_string()),
        ("dataFim", end.format("%d/%m/%Y").to_string()),
    ];
    read_response(
        send(client.get(endpoint).query(&query).timeout(timeout))?,
        MAX_GRIB,
    )
}
pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    super::validate_stations(request)?;
    request.variables(&["precipitation", "water_level", "discharge"])
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    use crate::acquisition::native::{check_valid, failure, native_source};
    use crate::acquisition::{SourceKind, StreamFailure};
    let crate::acquisition::native::NativeRoute {
        request,
        options,
        scratch,
        public,
        endpoints,
        sink,
        ..
    } = route;
    validate(request).map_err(|e| failure(StreamFailure::Invalid, e))?;
    check_valid(
        !request.stations.is_empty(),
        "ANA XML requires explicit stations",
    )?;
    let mut last = None;
    for station in &request.stations {
        for range in
            crate::acquisition::common::windows::windows(request.range, options.window_days.into())
        {
            options.pace(last)?;
            let bytes = download_at(
                public,
                &endpoints.ana,
                station,
                range.start,
                range.end,
                options.timeout,
            )?;
            last = Some(std::time::Instant::now());
            let batches = parse_with_options(
                &bytes,
                station,
                range,
                request.source_timezone.as_ref(),
                options.source_timezone_is_default,
                options.ana_invalid_measurements_as_missing,
            )
            .map_err(|e| failure(StreamFailure::Invalid, e))?;
            let mut source = native_source(
                request,
                range,
                format!("{station}/xml/{}-{}", range.start, range.end),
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
    Ok(())
}

pub(crate) fn import_native_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    options: &crate::acquisition::NativeOptions<'_>,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    for batch in parse_with_options(
        &std::fs::read(path)?,
        request.station()?,
        request.range,
        request.source_timezone.as_ref(),
        options.source_timezone_is_default,
        options.ana_invalid_measurements_as_missing,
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
    fn request_keeps_station_code_and_source_calendar_dates() {
        let (url, worker) = server(vec![response("200 OK", &[], b"<DataTable/>")]);
        download_at(
            &client(2, 5, true).unwrap(),
            &url,
            "00123",
            "2026-10-01".parse().unwrap(),
            "2026-10-02".parse().unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        let requests = worker.join().unwrap();
        let target = requests[0][0].split_whitespace().nth(1).unwrap();
        let url = reqwest::Url::parse(&format!("{url}{target}")).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["codEstacao"], "00123");
        assert_eq!(q["dataInicio"], "01/10/2026");
        assert_eq!(q["dataFim"], "02/10/2026");
    }
}

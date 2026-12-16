use crate::acquisition::common::{
    grib,
    http::{ProviderError, read_response, send},
};
use crate::acquisition::{Batch, Request};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use std::path::Path;

const MAX_GRIB: u64 = 32 * 1024 * 1024;
pub fn parse_file(path: &Path, bbox: [f64; 4]) -> Result<Vec<Batch>> {
    grib::read(path, bbox, "noaa", "gfs", "kg m^-2", validate_parameter)
}
fn validate_parameter(values: &[i64], ids: &str) -> Result<()> {
    ensure!(
        values[0] == 1 && values[1] == 8 && ids.contains("CENTER=7("),
        "unexpected Noaa parameter"
    );
    Ok(())
}
pub(crate) fn validate(request: &Request) -> Result<()> {
    request.reject_source_timezone()?;
    request.variables(&["precipitation"])
}
pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> Result<Vec<String>> {
    for batch in parse_file(path, request.bbox.context("forecast import requires bbox")?)? {
        emit(batch)?;
    }
    Ok(Vec::new())
}
pub fn forecast_leads() -> Vec<i64> {
    (3..=240)
        .step_by(3)
        .chain((252..=384).step_by(12))
        .collect()
}
pub(crate) fn fetch(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> Result<Vec<String>> {
    crate::acquisition::native::collect_fetch(
        request,
        path,
        emit,
        std::time::Duration::from_secs(120),
    )
}
pub(crate) const ENDPOINT: &str = "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl";
pub(crate) fn download_at(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    cycle: DateTime<Utc>,
    lead: i64,
    bbox: [f64; 4],
) -> Result<Vec<u8>, ProviderError> {
    let [west, south, east, north] = bbox;
    let query = [
        (
            "file",
            format!("gfs.t{}z.pgrb2.0p25.f{lead:03}", cycle.format("%H")),
        ),
        ("dir", format!("/gfs.{}/atmos", cycle.format("%Y%m%d/%H"))),
        ("var_APCP", "on".into()),
        ("lev_surface", "on".into()),
        ("subregion", String::new()),
        ("leftlon", west.to_string()),
        ("rightlon", east.to_string()),
        ("bottomlat", south.to_string()),
        ("toplat", north.to_string()),
    ];
    read_response(send(client.get(endpoint).query(&query))?, MAX_GRIB)
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    validate(route.request).map_err(|e| {
        crate::acquisition::native::failure(crate::acquisition::StreamFailure::Invalid, e)
    })?;
    let endpoint = route.endpoints.noaa.clone();
    crate::acquisition::native::forecast_native(
        route,
        forecast_leads(),
        |client, cycle, lead, bbox| {
            // This endpoint serves the declared 0.25-degree product. Include
            // neighboring centers needed by the local footprint-touch crop.
            let [west, south, east, north] = bbox;
            let source_bbox = [
                (west - 0.125).max(-180.),
                (south - 0.125).max(-90.),
                (east + 0.125).min(180.),
                (north + 0.125).min(90.),
            ];
            Ok(crate::acquisition::native::DownloadedSource {
                bytes: download_at(client, &endpoint, cycle, lead, source_bbox)?,
                supporting_receipts: vec![],
                source_artifacts: vec![],
            })
        },
        parse_file,
        std::time::Duration::from_secs(10),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::common::http::{
        client,
        test_support::{response, server},
    };
    #[test]
    fn filter_query_preserves_cycle_lead_and_crop() {
        let (url, worker) = server(vec![response("200 OK", &[], b"payload")]);
        download_at(
            &client(2, 5, true).unwrap(),
            &url,
            "2026-07-20T06:00:00Z".parse().unwrap(),
            12,
            [-55.0, -30.0, -50.0, -25.0],
        )
        .unwrap();
        let requests = worker.join().unwrap();
        let target = requests[0][0].split_whitespace().nth(1).unwrap();
        let url = reqwest::Url::parse(&format!("{url}{target}")).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["file"], "gfs.t06z.pgrb2.0p25.f012");
        assert_eq!(q["dir"], "/gfs.20260720/06/atmos");
        assert_eq!(q["var_APCP"], "on");
        assert_eq!(q["leftlon"], "-55");
        assert_eq!(q["toplat"], "-25");
    }
}

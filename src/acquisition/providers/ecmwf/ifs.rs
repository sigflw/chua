use crate::acquisition::common::{
    grib,
    http::{ProviderError, read_response, send},
};
use crate::acquisition::{Batch, Request};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use reqwest::{
    StatusCode,
    header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE},
};
use serde::Deserialize;
use std::path::Path;
const MAX_GRIB: u64 = 32 * 1024 * 1024;
pub fn parse_file(path: &Path, bbox: [f64; 4]) -> Result<Vec<Batch>> {
    grib::read(path, bbox, "ecmwf", "ifs", "m", validate_parameter)
}
fn validate_parameter(values: &[i64], ids: &str) -> Result<()> {
    ensure!(
        values[0] == 1
            && values[1] == 193
            && ids.contains("CENTER=98(")
            && ids.split_whitespace().any(|field| field == "LOCAL_TABLE=1"),
        "unexpected Ecmwf parameter"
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
    (0..=144).step_by(3).chain((150..=360).step_by(6)).collect()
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
pub(crate) const ENDPOINT: &str = "https://data.ecmwf.int/forecasts";
#[cfg(test)]
fn download_at(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    cycle: DateTime<Utc>,
    lead: i64,
) -> Result<Vec<u8>, ProviderError> {
    download_with_index(client, endpoint, cycle, lead).map(|(_, bytes)| bytes)
}
fn download_with_index(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    cycle: DateTime<Utc>,
    lead: i64,
) -> Result<(Vec<u8>, Vec<u8>), ProviderError> {
    let base = format!(
        "{}/{}/{}z/ifs/0p25/oper/{}-{lead}h-oper-fc",
        endpoint,
        cycle.format("%Y%m%d"),
        cycle.format("%H"),
        cycle.format("%Y%m%d%H0000")
    );
    let index = read_response(send(client.get(format!("{base}.index")))?, 4 * 1024 * 1024)?;
    let (start, length) = precipitation_range(&index)?;
    let end = start + length - 1;
    let response = send(
        client
            .get(format!("{base}.grib2"))
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes={start}-{end}")),
    )?;
    let expected_range = format!("bytes {start}-{end}/");
    let range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok());
    if response.status() != StatusCode::PARTIAL_CONTENT
        || range
            .and_then(|v| v.strip_prefix(&expected_range))
            .and_then(|total| total.parse::<u64>().ok())
            .is_none_or(|total| total <= end)
    {
        return Err(ProviderError::Invalid(
            "ECMWF response has an unexpected Content-Range".into(),
        ));
    }
    let bytes = read_response(response, length)?;
    if bytes.len() as u64 != length {
        return Err(ProviderError::Invalid(
            "ECMWF returned an incomplete byte range".into(),
        ));
    }
    Ok((index, bytes))
}
#[derive(Deserialize)]
struct IndexField<'a> {
    param: &'a str,
    levtype: &'a str,
    #[serde(rename = "_offset")]
    offset: u64,
    #[serde(rename = "_length")]
    length: u64,
}

fn precipitation_range(index: &[u8]) -> Result<(u64, u64), ProviderError> {
    let text = std::str::from_utf8(index)
        .map_err(|_| ProviderError::Invalid("ECMWF index must be UTF-8".into()))?;
    let mut matched = None;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let field: IndexField<'_> = serde_json::from_str(line)
            .map_err(|e| ProviderError::Invalid(format!("invalid ECMWF index entry: {e}")))?;
        if field.param == "tp" && field.levtype == "sfc" {
            if matched.is_some()
                || !(20..=MAX_GRIB).contains(&field.length)
                || field.offset.checked_add(field.length).is_none()
            {
                return Err(ProviderError::Invalid(
                    "invalid or duplicate ECMWF precipitation range".into(),
                ));
            }
            matched = Some((field.offset, field.length));
        }
    }
    matched.ok_or_else(|| ProviderError::Invalid("ECMWF index has no surface tp field".into()))
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    validate(route.request).map_err(|e| {
        crate::acquisition::native::failure(crate::acquisition::StreamFailure::Invalid, e)
    })?;
    let endpoint = route.endpoints.ecmwf.clone();
    let request = route.request;
    let scratch = route.scratch;
    let options = route.options;
    crate::acquisition::native::forecast_native(
        route,
        forecast_leads(),
        |client, cycle, lead, _| {
            let (index, bytes) = download_with_index(client, &endpoint, cycle, lead)?;
            let receipt = crate::acquisition::native::native_source(
                request,
                request.range,
                format!("ecmwf/{}/+{lead}h.index", cycle.to_rfc3339()),
                crate::acquisition::SourceKind::Catalog,
                &index,
                Some(lead),
                vec![],
            )?
            .receipt;
            let artifact =
                crate::acquisition::SourceArtifact::from_bytes(&index, scratch, options)?;
            Ok(crate::acquisition::native::DownloadedSource {
                bytes,
                supporting_receipts: vec![receipt],
                source_artifacts: vec![artifact],
            })
        },
        parse_file,
        std::time::Duration::from_secs(0),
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
    fn indexed_download_requests_and_checks_exact_byte_range() {
        let index = br#"{"param":"tp","levtype":"sfc","_offset":2,"_length":20}"#;
        let cycle = "2026-07-20T00:00:00Z".parse().unwrap();
        let (url, worker) = server(vec![
            response("200 OK", &[], index),
            response(
                "206 Partial Content",
                &[("Content-Range", "bytes 2-21/100")],
                b"01234567890123456789",
            ),
        ]);
        assert_eq!(
            download_at(&client(2, 5, true).unwrap(), &url, cycle, 3)
                .unwrap()
                .len(),
            20
        );
        let requests = worker.join().unwrap();
        assert!(
            requests[0][0].contains("20260720/00z/ifs/0p25/oper/20260720000000-3h-oper-fc.index")
        );
        assert!(
            requests[1]
                .iter()
                .any(|s| s.eq_ignore_ascii_case("range: bytes=2-21"))
        );
        let (url, worker) = server(vec![
            response("200 OK", &[], index),
            response(
                "206 Partial Content",
                &[("Content-Range", "bytes 3-22/100")],
                b"01234567890123456789",
            ),
        ]);
        assert!(download_at(&client(2, 5, true).unwrap(), &url, cycle, 3).is_err());
        worker.join().unwrap();
    }
}

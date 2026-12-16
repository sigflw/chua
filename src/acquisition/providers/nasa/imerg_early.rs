use crate::acquisition::Batch;
use crate::acquisition::common::grib::{bbox_key, validate_bbox};
use crate::acquisition::common::{
    http::{ProviderError, check_status, read_response, send},
    windows::windows,
};
use crate::store::{Axis, Block, Dataset};
use anyhow::{Context, Result as AnyResult};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::Url;
use reqwest::{
    StatusCode,
    blocking::Response,
    header::{AUTHORIZATION, LOCATION},
};
use rust_hdf5::{
    H5Dataset, H5File, LinkClass, StorageLayout, format::messages::datatype::IeeeFormat,
};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

const RESOLUTION: f64 = 0.1;

#[derive(Deserialize)]
struct Search {
    feed: Feed,
}

#[derive(Deserialize)]
struct Feed {
    entry: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    producer_granule_id: String,
    time_start: DateTime<Utc>,
    time_end: DateTime<Utc>,
    links: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    href: String,
    rel: Option<String>,
    #[serde(default)]
    inherited: bool,
}

pub struct ImergGranule {
    pub id: String,
    pub url: Url,
}

pub fn parse_catalog(
    bytes: &[u8],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<BTreeMap<DateTime<Utc>, ImergGranule>, String> {
    let search: Search = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let halfway = TimeDelta::minutes(30);
    let mut granules = BTreeMap::new();
    for entry in search.feed.entry {
        if !(start..end).contains(&entry.time_start) {
            continue;
        }
        let id = entry.producer_granule_id;
        if !id.starts_with("3B-HHR-E.MS.MRG.3IMERG.")
            || !id.ends_with(".HDF5")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(format!("invalid IMERG Early granule ID {id}"));
        }
        let duration = entry.time_end - entry.time_start;
        if duration < halfway - TimeDelta::seconds(1)
            || duration > halfway
            || (entry.time_start - start).num_milliseconds() % halfway.num_milliseconds() != 0
        {
            return Err(format!("invalid IMERG half-hour interval for {id}"));
        }
        let url = entry
            .links
            .iter()
            .filter(|link| {
                !link.inherited
                    && link
                        .rel
                        .as_deref()
                        .is_some_and(|rel| rel.ends_with("/data#"))
            })
            .filter_map(|link| Url::parse(&link.href).ok())
            .find(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("data.gesdisc.earthdata.nasa.gov")
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path().starts_with("/data/GPM_L3/GPM_3IMERGHHE.07/")
                    && url.path_segments().and_then(Iterator::last) == Some(id.as_str())
            })
            .ok_or_else(|| format!("no GES DISC download link for {id}"))?;
        if granules
            .insert(entry.time_start, ImergGranule { id, url })
            .is_some()
        {
            return Err(format!(
                "multiple IMERG Early granules at {}",
                entry.time_start
            ));
        }
    }
    Ok(granules)
}

fn coordinate(
    array: &H5Dataset,
    name: &str,
    origin: f64,
    max_size: usize,
) -> Result<Vec<f64>, String> {
    if array.shape() != [max_size] {
        return Err(format!(
            "expected {max_size} native IMERG {name} coordinates"
        ));
    }
    require_local_data(array)?;
    if !matches!(
        array.datatype().map_err(|e| e.to_string())?.ieee_format(),
        Some(IeeeFormat::Binary32 | IeeeFormat::Binary64)
    ) {
        return Err("expected floating-point IMERG coordinates".into());
    }
    let values = array.read_numeric_as::<f64>().map_err(|e| e.to_string())?;
    let native: Vec<_> = (0..max_size)
        .map(|i| origin + i as f64 * RESOLUTION)
        .collect();
    if values.len() != max_size
        || values
            .iter()
            .zip(&native)
            .any(|(raw, expected)| !raw.is_finite() || (raw - expected).abs() > 0.00002)
    {
        return Err(format!("unexpected IMERG {name} coordinate grid"));
    }
    Ok(native)
}

fn crop(axis: &[f64], lower: f64, upper: f64) -> std::ops::Range<usize> {
    let margin = RESOLUTION / 2.0;
    axis.partition_point(|&v| v + margin <= lower + 1e-10)
        ..axis.partition_point(|&v| v - margin < upper - 1e-10)
}

pub struct ImergField {
    pub latitudes: Vec<f64>,
    pub longitudes: Vec<f64>,
    pub rates: Vec<Option<f64>>,
}

pub fn read_imerg_granule(path: &Path, bbox: [f64; 4]) -> Result<ImergField, String> {
    let file = H5File::open(path).map_err(|e| e.to_string())?;
    if file
        .root_group()
        .link_class("Grid")
        .map_err(|e| e.to_string())?
        != LinkClass::Hard
    {
        return Err("IMERG Grid must be stored in the granule".into());
    }
    let group = file.root_group().group("Grid").map_err(|e| e.to_string())?;
    let [west, south, east, north] = bbox;
    let dataset = |name: &str| {
        if group.link_class(name).map_err(|e| e.to_string())? != LinkClass::Hard {
            return Err(format!("IMERG {name} must be stored in the granule"));
        }
        file.dataset(&format!("/Grid/{name}"))
            .map_err(|e| e.to_string())
    };
    let latitudes = coordinate(&dataset("lat")?, "latitude", -89.95, 1800)?;
    let longitudes = coordinate(&dataset("lon")?, "longitude", -179.95, 3600)?;
    let field = dataset("precipitation")?;
    require_local_data(&field)?;
    if field.shape() != [1, longitudes.len(), latitudes.len()]
        || field.datatype().map_err(|e| e.to_string())?.ieee_format() != Some(IeeeFormat::Binary32)
    {
        return Err("expected native IMERG float32 precipitation (time, lon, lat)".into());
    }
    let attrs = field.attr_names().map_err(|e| e.to_string())?;
    let has_attr = |name: &str| attrs.iter().any(|value| value == name);
    let units = if has_attr("Units") { "Units" } else { "units" };
    let units = field
        .attr(units)
        .and_then(|a| a.read_string())
        .map_err(|e| e.to_string())?;
    if !matches!(
        units.trim().to_ascii_lowercase().as_str(),
        "mm/hr" | "mm/hour" | "mm h-1" | "mm / hr"
    ) {
        return Err("expected IMERG precipitation rate units (mm/hr)".into());
    }
    let fill = if has_attr("_FillValue") {
        let attr = field.attr("_FillValue").map_err(|e| e.to_string())?;
        if attr.datatype().map_err(|e| e.to_string())?.ieee_format() != Some(IeeeFormat::Binary32) {
            return Err("expected a float32 IMERG _FillValue".into());
        }
        let values = attr.read_numeric_as::<f32>().map_err(|e| e.to_string())?;
        let [fill] = values.as_slice() else {
            return Err("invalid IMERG _FillValue length".into());
        };
        Some(*fill)
    } else {
        None
    };
    if has_attr("scale_factor") || has_attr("add_offset") {
        return Err("unexpected packed IMERG precipitation rates".into());
    }
    let y_indices = crop(&latitudes, south, north);
    let x_indices = crop(&longitudes, west, east);
    let dy = y_indices.len();
    let dx = x_indices.len();
    if dx == 0 || dy == 0 {
        return Err("empty IMERG coordinate crop".into());
    }
    let buffer = field
        .read_numeric_slice_as::<f32>(&[0, x_indices.start, y_indices.start], &[1, dx, dy])
        .map_err(|e| e.to_string())?;
    if buffer.len() != dx * dy {
        return Err("invalid IMERG precipitation payload length".into());
    }
    let rates = (0..dy)
        .flat_map(|iy| {
            let buffer = &buffer;
            (0..dx).map(move |ix| {
                let raw = buffer[ix * dy + iy];
                (raw.is_finite() && Some(raw) != fill).then_some(f64::from(raw))
            })
        })
        .collect();
    let latitudes = latitudes[y_indices].to_vec();
    let longitudes = longitudes[x_indices].to_vec();
    Ok(ImergField {
        latitudes,
        longitudes,
        rates,
    })
}

fn require_local_data(array: &H5Dataset) -> Result<(), String> {
    if array.storage_layout().map_err(|e| e.to_string())? == StorageLayout::Virtual
        || !array
            .external_files()
            .map_err(|e| e.to_string())?
            .is_empty()
    {
        return Err("IMERG data must be stored in the granule".into());
    }
    Ok(())
}

pub fn parse_file(path: &Path, time: DateTime<Utc>, bbox: [f64; 4]) -> AnyResult<Batch> {
    validate_bbox(bbox)?;
    let field = read_imerg_granule(path, bbox).map_err(anyhow::Error::msg)?;
    let id = format!("nasa/imerg-early/precipitation/{}", bbox_key(bbox));
    let mut attributes = BTreeMap::new();
    attributes.insert("interval_seconds".into(), "1800".into());
    attributes.insert("cadence_seconds".into(), "1800".into());
    attributes.insert("timestamp_position".into(), "interval_start".into());
    Ok(Batch {
        dataset: Dataset {
            id,
            provider: "nasa".into(),
            product: "imerg-early-v07".into(),
            station: None,
            variable: "precipitation".into(),
            units: "mm/hr".into(),
            statistic: "mean".into(),
            time_basis: crate::store::TimeBasis::OffsetTimestamps,
            attributes,
        },
        block: Block {
            times: vec![time.to_rfc3339()],
            axes: vec![
                Axis {
                    name: "latitude".into(),
                    units: "degrees_north".into(),
                    values: field.latitudes,
                },
                Axis {
                    name: "longitude".into(),
                    units: "degrees_east".into(),
                    values: field.longitudes,
                },
            ],
            values: field.rates,
        },
    })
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
pub(crate) fn import_file(
    request: &crate::acquisition::Request,
    path: &std::path::Path,
    emit: &mut dyn FnMut(crate::acquisition::Batch) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<String>> {
    emit(parse_file(
        path,
        request
            .cycle
            .context("IMERG file import requires --cycle")?,
        request.bbox.context("IMERG requires bbox")?,
    )?)?;
    Ok(Vec::new())
}
pub(crate) fn download_catalog(
    client: &reqwest::blocking::Client,
    temporal: &str,
) -> Result<Vec<u8>, ProviderError> {
    let query = [
        ("collection_concept_id", "C2723758340-GES_DISC"),
        ("page_size", "2000"),
        ("temporal", temporal),
    ];
    read_response(
        send(
            client
                .get("https://cmr.earthdata.nasa.gov/search/granules.json")
                .query(&query),
        )?,
        16 * 1024 * 1024,
    )
}
pub(crate) fn download_granule(
    client: &reqwest::blocking::Client,
    url: &Url,
    token: &reqwest::header::HeaderValue,
) -> Result<Vec<u8>, ProviderError> {
    download_imerg(url, |target, send_token| {
        let mut request = client.get(target.clone());
        if send_token {
            request = request.header(AUTHORIZATION, token.clone());
        }
        request
            .send()
            .map_err(|error| ProviderError::Unavailable(error.without_url().to_string()))
    })
}
const IMERG_ARCHIVE: &str = "data.gesdisc.earthdata.nasa.gov";
const IMERG_CDN: &str = "d2b3c3wh8s6en5.cloudfront.net";

fn imerg_host(url: &Url) -> Option<&str> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.host_str()
}

fn download_imerg(
    source: &Url,
    mut get: impl FnMut(&Url, bool) -> Result<Response, ProviderError>,
) -> Result<Vec<u8>, ProviderError> {
    if imerg_host(source) != Some(IMERG_ARCHIVE) {
        return Err(ProviderError::Invalid(
            "unexpected IMERG archive URL".into(),
        ));
    }
    let mut target = source.clone();
    for _ in 0..=5 {
        let response = get(&target, target.origin() == source.origin())?;
        if !matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            return read_response(check_status(response)?, 64 * 1024 * 1024);
        }
        target = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| target.join(location).ok())
            .ok_or_else(|| ProviderError::Invalid("invalid IMERG redirect location".into()))?;
        match imerg_host(&target) {
            Some(IMERG_ARCHIVE | IMERG_CDN) => (),
            Some("urs.earthdata.nasa.gov") => return Err(ProviderError::Invalid(
                "GES DISC redirected to Earthdata Login; check the user token and GES DISC access"
                    .into(),
            )),
            _ => {
                return Err(ProviderError::Invalid(
                    "unexpected IMERG redirect destination".into(),
                ));
            }
        }
    }
    Err(ProviderError::Invalid("too many IMERG redirects".into()))
}

pub(crate) fn validate(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    request.reject_source_timezone()?;
    request.variables(&["precipitation"])
}

pub(crate) fn visit_native(
    route: crate::acquisition::native::NativeRoute<'_, '_>,
) -> std::result::Result<(), crate::acquisition::StreamError> {
    use crate::acquisition::native::{failure, header, native_source, with_file};
    use crate::acquisition::{SourceKind, StreamFailure};
    let crate::acquisition::native::NativeRoute {
        request,
        options,
        client,
        scratch,
        sink,
        ..
    } = route;
    validate(request).map_err(|e| failure(StreamFailure::Invalid, e))?;
    let bbox = request
        .bbox
        .context("IMERG requires bbox")
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
    let token = header(options.earthdata_token, "EARTHDATA_TOKEN", "Bearer ")?;
    let mut last = None;
    for range in windows(request.range, 1) {
        options.pace(last)?;
        let start = range.start.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let end = start + TimeDelta::days(1);
        let bytes = download_catalog(
            client,
            &format!("{},{}", start.to_rfc3339(), end.to_rfc3339()),
        )?;
        last = Some(std::time::Instant::now());
        let granules =
            parse_catalog(&bytes, start, end).map_err(|e| failure(StreamFailure::Invalid, e))?;
        let mut catalog_source = native_source(
            request,
            range,
            format!("CMR/{start}/{end}"),
            SourceKind::Catalog,
            &bytes,
            None,
            vec![],
        )?;
        catalog_source
            .source_artifacts
            .push(crate::acquisition::SourceArtifact::from_bytes(
                &bytes, scratch, options,
            )?);
        sink(catalog_source)?;
        for (at, granule) in granules {
            options.pace(last)?;
            let bytes = download_granule(client, &granule.url, &token)?;
            last = Some(std::time::Instant::now());
            let (batches, artifact) = with_file(&bytes, scratch, options, |path| {
                Ok(vec![parse_file(path, at, bbox)?])
            })?;
            let mut source = native_source(
                request,
                range,
                granule.id,
                SourceKind::Data,
                &bytes,
                None,
                batches,
            )?;
            source.source_artifacts.push(artifact);
            sink(source)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::common::http::{
        client,
        test_support::{response, server},
    };
    #[test]
    fn redirects_do_not_forward_archive_credentials_to_the_cdn() {
        let (url, worker) = server(vec![
            response(
                "303 See Other",
                &[(
                    "Location",
                    "https://d2b3c3wh8s6en5.cloudfront.net/granule?signature=sample",
                )],
                &[],
            ),
            response("200 OK", &[], b"data"),
        ]);
        let client = client(2, 5, false).unwrap();
        let source = Url::parse("https://data.gesdisc.earthdata.nasa.gov/granule").unwrap();
        let mut calls = Vec::new();
        let bytes = download_imerg(&source, |target, send_token| {
            calls.push((target.host_str().unwrap().to_string(), send_token));
            let request = client.get(&url);
            let request = if send_token {
                request.header(AUTHORIZATION, "Bearer sample")
            } else {
                request
            };
            request
                .send()
                .map_err(|e| ProviderError::Unavailable(e.without_url().to_string()))
        })
        .unwrap();
        assert_eq!(bytes, b"data");
        assert_eq!(
            calls,
            [(IMERG_ARCHIVE.into(), true), (IMERG_CDN.into(), false)]
        );
        let requests = worker.join().unwrap();
        assert!(
            requests[0]
                .iter()
                .any(|s| s.eq_ignore_ascii_case("authorization: Bearer sample"))
        );
        assert!(
            !requests[1]
                .iter()
                .any(|s| s.to_lowercase().starts_with("authorization:"))
        );
    }
}

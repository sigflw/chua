//! Shared transport and native Zarr decoding for the two distinct PARDIG routes.
mod layout;
use crate::acquisition::{
    Batch, PardigLayout, Request,
    common::{grib, zarr},
};
use crate::store::{Dataset, TimeBasis};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, Duration, NaiveDate};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use zarrs::{array::Array, storage::AsyncReadableStorageTraits};
use zarrs_object_store::{
    AsyncObjectStore,
    object_store::{
        self, ObjectStore, ObjectStoreExt, gcp::GoogleCloudStorageBuilder, prefix::PrefixStore,
    },
};

/// Concrete product and coverage declarations are owned by each route module.
#[derive(Clone, Copy)]
pub(super) struct Route {
    pub product: &'static str,
    pub archive: &'static str,
    pub first_year: i32,
    pub last_archive_year: i32,
    pub live_prefix: Option<&'static str>,
}
pub(super) fn validate(route: Route, request: &Request) -> Result<()> {
    request.reject_source_timezone()?;
    grib::validate_bbox(request.bbox.context("PARDIG requires bbox")?)?;
    ensure!(
        request.stations.is_empty(),
        "PARDIG uses bbox, not stations"
    );
    ensure!(
        request.cycle.is_none(),
        "PARDIG does not accept a forecast cycle"
    );
    ensure!(
        request.pressure_levels.is_empty(),
        "PARDIG has no pressure levels"
    );
    request.variables(&["precipitation"])?;
    ensure!(
        request.range.start.year() >= route.first_year,
        "request precedes published PARDIG coverage"
    );
    if route.live_prefix.is_none() {
        ensure!(
            request.range.end.year() <= route.last_archive_year,
            "{} ends in {}",
            route.product.to_uppercase(),
            route.last_archive_year
        );
    }
    Ok(())
}
pub(super) fn paths(route: Route, request: &Request) -> impl Iterator<Item = String> + '_ {
    let archive =
        (request.range.start.year() <= route.last_archive_year).then(|| route.archive.to_owned());
    let first = request
        .range
        .start
        .max(NaiveDate::from_ymd_opt(route.last_archive_year + 1, 1, 1).unwrap())
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let end = request.range.end.and_hms_opt(23, 45, 0).unwrap();
    let live = route.live_prefix.into_iter().flat_map(move |prefix| {
        std::iter::successors(Some(first), |t| t.checked_add_signed(Duration::minutes(15)))
            .take_while(move |t| *t <= end)
            .map(move |t| format!("{prefix}/{}/predictions.zarr", t.format("%Y%m%dT%H%M%S")))
    });
    archive.into_iter().chain(live)
}
pub(super) fn cloud_error(error: &object_store::Error) -> &'static str {
    match error {
        object_store::Error::NotFound { .. } => "not found (404)",
        object_store::Error::PermissionDenied { .. } => "permission denied (403)",
        object_store::Error::Unauthenticated { .. } => "authentication required (401)",
        _ => "cloud transport/server failure",
    }
}
pub(super) fn fetch(
    route: Route,
    request: &Request,
    _path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    fetch_with_reader(route, request, None, emit)
}
pub(crate) fn fetch_bulk(
    request: &Request,
    path: &Path,
    file: Option<&Path>,
    layout: PardigLayout,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    let route = match request.source {
        crate::acquisition::Source::PardigNrt => super::pardig_nrt::ROUTE,
        crate::acquisition::Source::PardigLr => super::pardig_lr::ROUTE,
        _ => bail!("expected a PARDIG product"),
    };
    if let Some(file) = file {
        validate(route, request)?;
        return tokio::runtime::Runtime::new()?
            .block_on(layout::read_local(route, request, file, path, emit));
    }
    fetch_with_reader(route, request, Some((path, layout)), emit)
}
fn fetch_with_reader(
    route: Route,
    request: &Request,
    layout: Option<(&Path, PardigLayout)>,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(route, request)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        // Public HTTP avoids consulting credentials at all on the anonymous path.
        let public = object_store::http::HttpBuilder::new()
            .with_url("https://storage.googleapis.com/pardig_1")
            .build().map_err(|_| anyhow::anyhow!("cannot configure public PARDIG HTTP access"))?;
        let authenticate = || GoogleCloudStorageBuilder::from_env().with_bucket_name("pardig_1").build()
            .map(|s| Arc::new(s) as Arc<dyn ObjectStore>).map_err(|_| anyhow::anyhow!("cannot configure PARDIG GCS credentials; check Application Default Credentials"));
        fetch_cloud(route, request, Arc::new(public), authenticate, layout, emit).await
    })
}
async fn fetch_cloud(
    route: Route,
    request: &Request,
    mut bucket: Arc<dyn ObjectStore>,
    authenticate: impl Fn() -> Result<Arc<dyn ObjectStore>>,
    layout: Option<(&Path, PardigLayout)>,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    let mut authenticated = false;
    let mut warnings = Vec::new();
    let mut missing = 0;
    for path in paths(route, request) {
        let key = object_store::path::Path::from(format!("{path}/zarr.json"));
        let mut result = bucket.get(&key).await;
        if matches!(
            result,
            Err(object_store::Error::PermissionDenied { .. }
                | object_store::Error::Unauthenticated { .. })
        ) && !authenticated
        {
            bucket = authenticate()?;
            authenticated = true;
            result = bucket.get(&key).await;
        }
        match result {
            Ok(_) => {}
            Err(object_store::Error::NotFound { .. }) if path != route.archive => {
                missing += 1;
                continue;
            }
            Err(e) => bail!("PARDIG {path}: {}", cloud_error(&e)),
        }
        let mut emission_error = None;
        let mut publish = |batch| match emit(batch) {
            Ok(()) => Ok(()),
            Err(e) => {
                emission_error = Some(e);
                bail!("collection emission failed")
            }
        };
        let result = if let Some((scratch, strategy)) = layout {
            layout::read_cloud(
                route,
                request,
                bucket.clone(),
                path,
                scratch,
                strategy,
                &mut publish,
            )
            .await
            .map(|summary| warnings.push(summary))
        } else {
            let store = Arc::new(AsyncObjectStore::new(PrefixStore::new(
                bucket.clone(),
                path,
            )));
            read(route, store, request, &mut publish).await
        };
        if let Some(error) = emission_error {
            return Err(error);
        }
        result.map_err(|_| anyhow::anyhow!("PARDIG Zarr read failed (metadata, chunk, authentication, or transport); no frame was synthesized"))?;
    }
    if missing > 0 {
        warnings.push(format!(
            "{missing} requested {} frames are unpublished or missing (404); skipped without filling",
            route.product.to_uppercase()
        ));
    }
    Ok(warnings)
}
pub(super) fn import_file(
    route: Route,
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(route, request)?;
    ensure!(
        path.is_dir(),
        "PARDIG import requires a retained native Zarr directory"
    );
    let store = object_store::local::LocalFileSystem::new_with_prefix(path)?;
    tokio::runtime::Runtime::new()?.block_on(read(
        route,
        Arc::new(AsyncObjectStore::new(store)),
        request,
        emit,
    ))?;
    Ok(vec![])
}
async fn read<T: ?Sized + AsyncReadableStorageTraits + 'static>(
    route: Route,
    store: Arc<T>,
    request: &Request,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let array = Array::async_open(store.clone(), "/precipitation").await?;
    ensure!(
        array.data_type() == &zarrs::array::data_type::float32(),
        "PARDIG precipitation must be native float32"
    );
    ensure!(
        zarr::attribute(&array, "units").as_deref() == Some("m h**-1"),
        "unexpected PARDIG precipitation units"
    );
    let dims = zarr::dimensions(&array)?;
    ensure!(
        dims == ["time", "latitude", "longitude"] || dims == ["latitude", "longitude"],
        "unexpected PARDIG dimensions"
    );
    let mut attributes = BTreeMap::new();
    attributes.insert("cadence_seconds".into(), "900".into());
    attributes.insert("step_type".into(), "instant".into());
    let dataset = Dataset {
        id: format!(
            "google/{}/precipitation/bbox={}",
            route.product,
            grib::bbox_key(request.bbox.unwrap())
        ),
        provider: "google".into(),
        product: route.product.into(),
        station: None,
        variable: "precipitation".into(),
        units: "m h**-1".into(),
        statistic: "instantaneous".into(),
        time_basis: TimeBasis::OffsetTimestamps,
        attributes,
    };
    zarr::read_variable(
        store,
        "",
        "precipitation",
        request,
        dataset,
        zarr::TimePolicy::Utc,
        emit,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::super::{pardig_lr, pardig_nrt};
    use super::*;
    use crate::acquisition::{DateRange, Source};
    use crate::store::{Collection, Selection};
    use object_store::{RetryConfig, http::HttpBuilder, local::LocalFileSystem};
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    use zarrs::{
        array::{ArrayBuilder, data_type},
        group::GroupBuilder,
    };

    fn request(source: Source, date: &str) -> Request {
        let date = date.parse().unwrap();
        let mut r = Request::new(source, DateRange::new(date, date).unwrap());
        r.bbox = Some([-11., -1., 1., 1.]);
        r
    }
    fn tempdir() -> Result<tempfile::TempDir> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&root)?;
        Ok(tempfile::tempdir_in(root)?)
    }
    async fn fixture(path: &Path, scalar: bool, time: i64) -> Result<()> {
        std::fs::create_dir_all(path)?;
        let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
            path,
        )?));
        GroupBuilder::new()
            .build(store.clone(), "/")?
            .async_store_metadata()
            .await?;
        let time_shape = if scalar { vec![] } else { vec![2] };
        let time_dims = if scalar { vec![] } else { vec!["time"] };
        let mut t = ArrayBuilder::new(time_shape.clone(), time_shape, data_type::int64(), i64::MIN)
            .dimension_names(Some(time_dims))
            .build(store.clone(), "/time")?;
        t.attributes_mut().insert(
            "units".into(),
            "nanoseconds since 1970-01-01 00:00:00".into(),
        );
        t.async_store_metadata().await?;
        let times = if scalar {
            vec![time]
        } else {
            vec![time, time + 900_000_000_000]
        };
        t.async_store_array_subset(&t.subset_all(), &times).await?;
        for (name, values, unit) in [
            ("latitude", vec![-2., 0., 2.], "degrees_north"),
            ("longitude", vec![0., 180., 350.], "degrees_east"),
        ] {
            let mut a = ArrayBuilder::new(vec![3], vec![3], data_type::float64(), f64::NAN)
                .dimension_names(Some([name]))
                .build(store.clone(), &format!("/{name}"))?;
            a.attributes_mut().insert("units".into(), unit.into());
            a.async_store_metadata().await?;
            a.async_store_array_subset(&a.subset_all(), &values).await?;
        }
        let (shape, dims) = if scalar {
            (vec![3, 3], vec!["latitude", "longitude"])
        } else {
            (vec![2, 3, 3], vec!["time", "latitude", "longitude"])
        };
        let mut a = ArrayBuilder::new(shape.clone(), shape, data_type::float32(), f32::NAN)
            .dimension_names(Some(dims))
            .build(store.clone(), "/precipitation")?;
        a.attributes_mut().insert("units".into(), "m h**-1".into());
        a.attributes_mut()
            .insert("step_type".into(), "instant".into());
        a.async_store_metadata().await?;
        let mut values = vec![0.001f32; if scalar { 9 } else { 18 }];
        values[5] = f32::NAN;
        a.async_store_array_subset(&a.subset_all(), &values).await?;
        Ok(())
    }
    #[test]
    fn validates_options_aliases_and_archive_live_boundary() -> Result<()> {
        assert_eq!("pardig".parse::<Source>()?, Source::PardigNrt);
        assert_eq!("pardig-lr".parse::<Source>()?, Source::PardigLr);
        let mut r = request(Source::PardigNrt, "2025-12-31");
        r.range.end = "2026-01-01".parse()?;
        let paths = paths(pardig_nrt::ROUTE, &r).collect::<Vec<_>>();
        assert_eq!(paths.len(), 97);
        assert_eq!(paths[0], pardig_nrt::ROUTE.archive);
        assert_eq!(
            paths[1],
            "NRT/zarr/2026_to_present/20260101T000000/predictions.zarr"
        );
        assert!(paths[96].contains("20260101T234500"));
        assert!(validate(pardig_lr::ROUTE, &r).is_err());
        assert!(validate(pardig_nrt::ROUTE, &request(Source::PardigNrt, "2015-12-31")).is_err());
        for invalid in 0..6 {
            let mut r = r.clone();
            match invalid {
                0 => r.bbox = None,
                1 => r.stations.push("station".into()),
                2 => r.cycle = Some(chrono::Utc::now()),
                3 => r.pressure_levels.push(500),
                4 => r.source_timezone = Some("UTC".parse()?),
                _ => r.variables.push("rain".into()),
            }
            assert!(validate(pardig_nrt::ROUTE, &r).is_err());
        }
        Ok(())
    }
    #[test]
    fn local_archive_and_scalar_roundtrip_preserve_native_measurement() -> Result<()> {
        for (source, scalar, date) in [
            (Source::PardigLr, false, "2023-12-31"),
            (Source::PardigNrt, true, "2026-01-01"),
        ] {
            let dir = tempdir()?;
            let native = dir.path().join("native.zarr");
            let timestamp = date
                .parse::<NaiveDate>()?
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_nanos_opt()
                .unwrap()
                + 1;
            tokio::runtime::Runtime::new()?.block_on(fixture(&native, scalar, timestamp))?;
            let mut collection = Collection::create(dir.path().join("collection"))?;
            let report =
                crate::acquisition::import_file(&mut collection, &request(source, date), &native)?;
            assert_eq!(report.samples, if scalar { 1 } else { 2 });
            let entry = collection.list()?.remove(0);
            assert_eq!(entry.dataset.units, "m h**-1");
            assert_eq!(entry.dataset.statistic, "instantaneous");
            assert_eq!(entry.dataset.attributes["cadence_seconds"], "900");
            for key in ["interval_seconds", "timestamp_position", "interval_start"] {
                assert!(!entry.dataset.attributes.contains_key(key));
            }
            let block = collection.read(&entry.dataset.id, &Selection::default())?;
            assert!(block.times[0].ends_with("00:00:00.000000001Z"));
            assert_eq!(block.axes[0].values, [0.]);
            assert_eq!(block.axes[1].values, [0., 350.]);
            assert_eq!(block.values[0], Some(f64::from(0.001f32)));
            assert_eq!(block.values[1], None);
        }
        Ok(())
    }
    #[test]
    fn archive_and_live_append_to_same_variant_and_overlap_stays_separate() -> Result<()> {
        let dir = tempdir()?;
        let runtime = tokio::runtime::Runtime::new()?;
        let mut collection = Collection::create(dir.path().join("collection"))?;
        for (scalar, date) in [(false, "2025-12-31"), (true, "2026-01-01")] {
            let path = dir.path().join(date);
            let tick = date
                .parse::<NaiveDate>()?
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_nanos_opt()
                .unwrap();
            runtime.block_on(fixture(&path, scalar, tick))?;
            crate::acquisition::import_file(
                &mut collection,
                &request(Source::PardigNrt, date),
                &path,
            )?;
        }
        let entry = collection.list()?.remove(0);
        assert_eq!(
            collection
                .read(&entry.dataset.id, &Selection::default())?
                .times
                .len(),
            3
        );
        let path = dir.path().join("overlap");
        let tick = "2023-01-01"
            .parse::<NaiveDate>()?
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_nanos_opt()
            .unwrap();
        runtime.block_on(fixture(&path, false, tick))?;
        for source in [Source::PardigNrt, Source::PardigLr] {
            crate::acquisition::import_file(
                &mut collection,
                &request(source, "2023-01-01"),
                &path,
            )?;
        }
        let entries = collection.list()?;
        assert_eq!(entries.len(), 2);
        assert_ne!(entries[0].dataset.id, entries[1].dataset.id);
        Ok(())
    }
    // A protocol-level mock: all paths are absent or denied and response bodies
    // deliberately contain credential-looking data that must never reach errors.
    type MockCloud = (Arc<dyn ObjectStore>, std::thread::JoinHandle<Vec<String>>);
    fn mock_http(status: u16) -> Result<MockCloud> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let count = if status == 404 { 96 } else { 1 };
        let task = std::thread::spawn(move || {
            let mut paths = vec![];
            for stream in listener.incoming().take(count) {
                let mut stream = stream.unwrap();
                let mut buffer = [0; 8192];
                let len = stream.read(&mut buffer).unwrap();
                paths.push(
                    String::from_utf8_lossy(&buffer[..len])
                        .lines()
                        .next()
                        .unwrap()
                        .to_owned(),
                );
                let body = "secret-access-token";
                write!(stream, "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            paths
        });
        let store = HttpBuilder::new()
            .with_url(url)
            .with_client_options(object_store::ClientOptions::new().with_allow_http(true))
            .with_retry(RetryConfig {
                max_retries: 0,
                ..Default::default()
            })
            .build()?;
        Ok((Arc::new(store), task))
    }
    #[test]
    fn cloud_404_is_skipped_auth_and_server_failures_are_not_and_secrets_are_redacted() -> Result<()>
    {
        let runtime = tokio::runtime::Runtime::new()?;
        let r = request(Source::PardigNrt, "2026-01-01");
        let (store, task) = mock_http(404)?;
        let warnings = runtime.block_on(fetch_cloud(
            pardig_nrt::ROUTE,
            &r,
            store,
            || bail!("unexpected auth"),
            None,
            &mut |_| bail!("unexpected frame"),
        ))?;
        assert!(warnings[0].starts_with("96 requested"));
        let requests = task.join().unwrap();
        assert_eq!(requests.len(), 96);
        assert!(requests.first().unwrap().contains("20260101T000000"));
        assert!(requests.last().unwrap().contains("20260101T234500"));
        let r = request(Source::PardigNrt, "2025-01-01");
        for status in [401, 403, 500] {
            let (store, task) = mock_http(status)?;
            let auth_called = std::cell::Cell::new(false);
            let error = runtime
                .block_on(fetch_cloud(
                    pardig_nrt::ROUTE,
                    &r,
                    store.clone(),
                    || {
                        auth_called.set(true);
                        Ok(Arc::new(object_store::memory::InMemory::new()))
                    },
                    None,
                    &mut |_| Ok(()),
                ))
                .unwrap_err();
            // An authenticated retry with an absent required archive must fail.
            let text = format!("{error:#}");
            assert!(!text.contains("secret-access-token"));
            assert_eq!(auth_called.get(), status != 500);
            task.join().unwrap();
        }
        Ok(())
    }
    #[test]
    #[ignore = "reads public GCS PARDIG archive and live frame chunks"]
    fn live_first_frames() -> Result<()> {
        for (source, route, date) in [
            (Source::PardigLr, pardig_lr::ROUTE, "1999-01-01"),
            (Source::PardigNrt, pardig_nrt::ROUTE, "2016-01-01"),
            (Source::PardigNrt, pardig_nrt::ROUTE, "2026-09-01"),
        ] {
            let mut request = request(source, date);
            request.bbox = Some([0., 0., 0.01, 0.01]);
            let mut first = None;
            let error = fetch(route, &request, Path::new("."), &mut |batch| {
                first = Some(batch);
                bail!("first-frame-complete")
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "first-frame-complete");
            let batch = first.context("no public frame emitted")?;
            assert_eq!(batch.block.values.len(), 1);
            assert_eq!(batch.dataset.units, "m h**-1");
            println!(
                "{} {} {:?}",
                route.product, batch.block.times[0], batch.block.values
            );
        }
        Ok(())
    }
}

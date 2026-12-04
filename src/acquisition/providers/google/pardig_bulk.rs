//! Chunk-once historical reads. A bounded native float32 spool transposes
//! time-series chunks into time-first output without re-reading cloud chunks.
use super::{pardig, pardig_lr, pardig_nrt};
use crate::acquisition::{
    Batch, PardigLayout, Request, Source,
    common::{grib, zarr},
};
use crate::store::{Axis, Block, Dataset, TimeBasis};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use zarrs::{
    array::{Array, data_type},
    storage::AsyncReadableStorageTraits,
};
use zarrs_object_store::{
    AsyncObjectStore,
    object_store::{
        self, ObjectStore, ObjectStoreExt, gcp::GoogleCloudStorageBuilder, prefix::PrefixStore,
    },
};

struct Plan<T: ?Sized> {
    array: Array<T>,
    dataset: Dataset,
    times: Vec<String>,
    axes: Vec<Axis>,
    chunks: Vec<usize>,
    groups: Vec<BTreeMap<usize, Vec<(usize, usize)>>>,
    missing: Vec<f64>,
    cost: u128,
}
async fn plan<T: ?Sized + AsyncReadableStorageTraits + 'static>(
    store: Arc<T>,
    request: &Request,
    route: pardig::Route,
) -> Result<Plan<T>> {
    let array = Array::async_open(store.clone(), "/precipitation").await?;
    ensure!(
        array.data_type() == &data_type::float32(),
        "PARDIG precipitation must be float32"
    );
    ensure!(
        zarr::attribute(&array, "units").as_deref() == Some("m h**-1"),
        "unexpected PARDIG units"
    );
    let dims = zarr::dimensions(&array)?;
    ensure!(
        dims == ["time", "latitude", "longitude"] || dims == ["latitude", "longitude"],
        "unexpected PARDIG dimensions"
    );
    ensure!(
        !array.attributes().contains_key("scale_factor")
            && !array.attributes().contains_key("add_offset"),
        "packed PARDIG values are unsupported"
    );
    let time = Array::async_open(store.clone(), "/time").await?;
    ensure!(
        !time.attributes().contains_key("scale_factor")
            && !time.attributes().contains_key("add_offset"),
        "packed PARDIG time coordinate is unsupported"
    );
    let units = zarr::attribute(&time, "units").unwrap_or_else(|| time.data_type().to_string());
    let calendar = zarr::attribute(&time, "calendar").unwrap_or_else(|| "standard".into());
    let times = if time.data_type().is::<data_type::NumpyDateTime64DataType>() {
        time.async_retrieve_array_subset::<Vec<DateTime<Utc>>>(&time.subset_all())
            .await?
            .into_iter()
            .map(|t| {
                ensure!(
                    t != DateTime::<Utc>::MIN_UTC,
                    "missing datetime64 coordinate"
                );
                Ok(t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
            })
            .collect::<Result<Vec<_>>>()?
    } else if time.data_type() == &data_type::int64() {
        zarr::cf_integer_times(
            &time
                .async_retrieve_array_subset::<Vec<i64>>(&time.subset_all())
                .await?,
            &units,
            &calendar,
        )?
    } else {
        zarr::cf_times(
            &zarr::numeric(&time, &time.subset_all()).await?,
            &units,
            &calendar,
            zarr::TimePolicy::Utc,
        )?
    };
    let ticks = TimeBasis::OffsetTimestamps.keys(&times)?;
    ensure!(
        ticks.windows(2).all(|p| p[0] < p[1]),
        "unordered PARDIG times"
    );
    ensure!(
        if dims.len() == 3 {
            array.shape()[0] as usize == times.len()
        } else {
            times.len() == 1
        },
        "PARDIG time coordinate length mismatch"
    );
    let ti = times
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            request
                .range
                .contains(chrono::NaiveDate::parse_from_str(&t[..10], "%Y-%m-%d").ok()?)
                .then_some(i)
        })
        .collect::<Vec<_>>();
    let [west, south, east, north] = request.bbox.context("PARDIG requires bbox")?;
    let mut axes = Vec::new();
    let mut selected = vec![ti.clone()];
    for (name, lower, upper) in [("latitude", south, north), ("longitude", west, east)] {
        let coord = Array::async_open(store.clone(), &format!("/{name}")).await?;
        ensure!(
            !coord.attributes().contains_key("scale_factor")
                && !coord.attributes().contains_key("add_offset"),
            "packed PARDIG coordinates are unsupported"
        );
        let dim = if name == "latitude" {
            dims.len() - 2
        } else {
            dims.len() - 1
        };
        ensure!(
            coord.shape() == [array.shape()[dim]],
            "PARDIG coordinate length differs from field shape"
        );
        let values = zarr::numeric(&coord, &coord.subset_all()).await?;
        let indices = values
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let x = if name == "longitude" {
                    (v + 180.).rem_euclid(360.) - 180.
                } else {
                    *v
                };
                (x >= lower && x <= upper).then_some(i)
            })
            .collect::<Vec<_>>();
        ensure!(
            !indices.is_empty(),
            "PARDIG bbox selects no {name} coordinates"
        );
        axes.push(Axis {
            name: name.into(),
            units: zarr::attribute(&coord, "units").context("coordinate has no units")?,
            values: indices.iter().map(|i| values[*i]).collect(),
        });
        selected.push(indices);
    }
    ensure!(
        axes[0]
            .values
            .len()
            .checked_mul(axes[1].values.len())
            .is_some_and(|n| n <= 16 * 1024 * 1024),
        "PARDIG selected frame exceeds 16M cells"
    );
    let mut chunks =
        zarr::regular_chunks(&array)?.context("PARDIG requires a regular Zarr v3 chunk grid")?;
    if dims.len() == 2 {
        chunks.insert(0, 1);
    }
    ensure!(chunks.len() == 3, "invalid chunk dimensions");
    let bytes = zarr::decoded_bytes(&chunks, 4).context("chunk size overflow")?;
    ensure!(
        bytes <= 512 * 1024 * 1024,
        "PARDIG decoded chunk exceeds 512 MiB"
    );
    let groups: Vec<_> = selected
        .iter()
        .zip(&chunks)
        .map(|(indices, size)| zarr::group_indices(indices, *size))
        .collect();
    let cost = groups
        .iter()
        .try_fold(bytes as u128, |total, g| total.checked_mul(g.len() as u128))
        .context("PARDIG decoded cost overflow")?;
    let mut attributes = BTreeMap::from([
        ("cadence_seconds".into(), "900".into()),
        ("step_type".into(), "instant".into()),
        ("source_time_units".into(), units),
        ("source_time_calendar".into(), calendar),
    ]);
    let tm = serde_json::to_value(time.metadata())?;
    if let Some(dtype) = tm.get("data_type") {
        attributes.insert("source_time_data_type".into(), dtype.to_string());
    }
    for (k, v) in array.attributes() {
        attributes.insert(format!("source_{k}"), v.to_string());
    }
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
    let missing = ["_FillValue", "missing_value"]
        .iter()
        .filter_map(|key| array.attributes().get(*key))
        .flat_map(|v| v.as_array().cloned().unwrap_or_else(|| vec![v.clone()]))
        .filter_map(|v| v.as_f64())
        .collect();
    Ok(Plan {
        array,
        dataset,
        times: ti.iter().map(|i| times[*i].clone()).collect(),
        axes,
        chunks,
        groups,
        missing,
        cost,
    })
}
struct Tile {
    path: PathBuf,
    time: usize,
    nt: usize,
    y: usize,
    ny: usize,
    x: usize,
    nx: usize,
}
async fn read<T: ?Sized + AsyncReadableStorageTraits + 'static>(
    p: Plan<T>,
    scratch: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<usize> {
    if p.times.is_empty() {
        return Ok(0);
    }
    let temp = tempfile::tempdir_in(scratch)?;
    let mut tiles = Vec::new();
    let two_dim = p.array.shape().len() == 2;
    for (tc, ts) in &p.groups[0] {
        for (yc, ys) in &p.groups[1] {
            for (xc, xs) in &p.groups[2] {
                let indices = if two_dim {
                    vec![*yc as u64, *xc as u64]
                } else {
                    vec![*tc as u64, *yc as u64, *xc as u64]
                };
                let raw = p
                    .array
                    .async_retrieve_chunk_if_exists::<Vec<f32>>(&indices)
                    .await?
                    .context("requested historical PARDIG chunk is missing")?;
                ensure!(
                    raw.len() == p.chunks.iter().product::<usize>(),
                    "decoded PARDIG chunk shape mismatch"
                );
                let path = temp.path().join(format!("{}.f32", tiles.len()));
                let mut file = BufWriter::new(File::create(&path)?);
                for (t, _) in ts {
                    for (y, _) in ys {
                        for (x, _) in xs {
                            let index = ((t - tc * p.chunks[0]) * p.chunks[1]
                                + (y - yc * p.chunks[1]))
                                * p.chunks[2]
                                + (x - xc * p.chunks[2]);
                            ensure!(!raw[index].is_infinite(), "infinite PARDIG value");
                            file.write_all(&raw[index].to_le_bytes())?;
                        }
                    }
                }
                file.flush()?;
                tiles.push(Tile {
                    path,
                    time: ts[0].1,
                    nt: ts.len(),
                    y: ys[0].1,
                    ny: ys.len(),
                    x: xs[0].1,
                    nx: xs.len(),
                });
            }
        }
    }
    let ny = p.axes[0].values.len();
    let nx = p.axes[1].values.len();
    let frame = ny * nx;
    let block_len = (1_048_576 / frame).clamp(1, 65_536);
    for start in (0..p.times.len()).step_by(block_len) {
        let end = (start + block_len).min(p.times.len());
        let mut values = vec![None; (end - start) * frame];
        for tile in &tiles {
            let first = start.max(tile.time);
            let last = end.min(tile.time + tile.nt);
            if first >= last {
                continue;
            }
            let mut file = File::open(&tile.path)?;
            file.seek(SeekFrom::Start(
                ((first - tile.time) * tile.ny * tile.nx * 4) as u64,
            ))?;
            let mut bytes = vec![0; (last - first) * tile.ny * tile.nx * 4];
            file.read_exact(&mut bytes)?;
            let mut offset = 0;
            for t in first..last {
                for y in 0..tile.ny {
                    for x in 0..tile.nx {
                        let v = f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
                        offset += 4;
                        values[(t - start) * frame + (tile.y + y) * nx + tile.x + x] =
                            if v.is_nan() || p.missing.contains(&f64::from(v)) {
                                None
                            } else {
                                Some(f64::from(v))
                            };
                    }
                }
            }
        }
        emit(Batch {
            dataset: p.dataset.clone(),
            block: Block {
                times: p.times[start..end].to_vec(),
                axes: p.axes.clone(),
                values,
            },
        })?;
    }
    Ok(tiles.len())
}
pub(crate) fn fetch(
    request: &Request,
    path: &Path,
    file: Option<&Path>,
    layout: PardigLayout,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    let route = if request.source == Source::PardigNrt {
        pardig_nrt::ROUTE
    } else {
        pardig_lr::ROUTE
    };
    pardig::validate(route, request)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        if let Some(file) = file {
            let store = Arc::new(AsyncObjectStore::new(
                object_store::local::LocalFileSystem::new_with_prefix(file)?,
            ));
            let p = plan(store, request, route).await?;
            let chunks = read(p, path, emit).await?;
            return Ok(vec![format!(
                "PARDIG native local read: {chunks} data chunks decoded once"
            )]);
        }
        let public = object_store::http::HttpBuilder::new()
            .with_url("https://storage.googleapis.com/pardig_1")
            .build()
            .map_err(|_| anyhow::anyhow!("cannot configure public PARDIG access"))?;
        let mut bucket: Arc<dyn ObjectStore> = Arc::new(public);
        let mut warnings = Vec::new();
        let mut authenticated = false;
        let mut missing = 0;
        for original in pardig::paths(route, request) {
            let mut result = bucket
                .get(&object_store::path::Path::from(format!("{original}/zarr.json")))
                .await;
            if matches!(
                result,
                Err(object_store::Error::PermissionDenied { .. }
                    | object_store::Error::Unauthenticated { .. })
            ) && !authenticated
            {
                bucket = Arc::new(
                    GoogleCloudStorageBuilder::from_env()
                        .with_bucket_name("pardig_1")
                        .build()
                        .map_err(|_| anyhow::anyhow!("cannot configure PARDIG ADC credentials"))?,
                );
                authenticated = true;
                result = bucket
                    .get(&object_store::path::Path::from(format!("{original}/zarr.json")))
                    .await;
            }
            match result {
                Ok(_) => {},
                Err(object_store::Error::NotFound { .. }) if original != route.archive => {
                    missing += 1;
                    continue;
                },
                Err(e) => anyhow::bail!("PARDIG {original}: {}", pardig::cloud_error(&e)),
            }
            let store = Arc::new(AsyncObjectStore::new(PrefixStore::new(
                bucket.clone(), original.clone(),
            )));
            let spatial = plan(store, request, route).await;
            let is_archive = original == route.archive;
            let mut chosen = "spatial";
            let selected = if is_archive && layout != PardigLayout::Spatial {
                let ts_path = original.replacen("/zarr/", "/zarr_rechunked_as_timeseries/", 1);
                let store = Arc::new(AsyncObjectStore::new(PrefixStore::new(
                    bucket.clone(), ts_path,
                )));
                let ts = plan(store, request, route).await;
                match (spatial, ts, layout) {
                    (_, Ok(ts), PardigLayout::Timeseries) => {
                        chosen = "timeseries";
                        Ok(ts)
                    },
                    (Ok(spatial), Ok(ts), _) if ts.cost < spatial.cost => {
                        chosen = "timeseries";
                        Ok(ts)
                    },
                    (Ok(spatial), _, PardigLayout::Auto) => Ok(spatial),
                    (Err(_), Ok(ts), PardigLayout::Auto) => {
                        chosen = "timeseries";
                        Ok(ts)
                    },
                    _ => anyhow::bail!("PARDIG archive layout metadata is unavailable or invalid"),
                }
            } else {
                spatial
            };
            let selected = selected
                .map_err(|_| anyhow::anyhow!("PARDIG metadata read failed; no frame synthesized"))?;
            let cost = selected.cost;
            // Cloud errors must not expose credential endpoints or response bodies.
            let mut emission_error = None;
            let count = read(selected, path, &mut |b| match emit(b) {
                Ok(()) => Ok(()),
                Err(e) => {
                    emission_error = Some(e);
                    anyhow::bail!("collection emission failed")
                },
            }).await;
            if let Some(e) = emission_error {
                return Err(e);
            }
            let chunks = count
                .map_err(|_| anyhow::anyhow!("PARDIG chunk read/staging failed; no frame synthesized"))?;
            warnings.push(format!(
                "PARDIG {chosen} layout: {chunks} data chunks decoded once; estimated decoded bytes={cost}"
            ));
        }
        if missing > 0 {
            warnings.push(format!(
                "{missing} unpublished/missing live PARDIG frames skipped without filling"
            ));
        }
        Ok(warnings)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{AcquisitionOptions, DateRange};
    use object_store::local::LocalFileSystem;
    use std::{
        net::{TcpListener, TcpStream},
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };
    use zarrs::{array::ArrayBuilder, group::GroupBuilder};
    fn directory() -> tempfile::TempDir {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/lib-improvements/pardig-tests");
        std::fs::create_dir_all(&p).unwrap();
        tempfile::tempdir_in(p).unwrap()
    }
    async fn fixture(path: &Path, chunks: Vec<u64>) -> Result<()> {
        std::fs::create_dir_all(path)?;
        let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
            path,
        )?));
        GroupBuilder::new()
            .build(store.clone(), "/")?
            .async_store_metadata()
            .await?;
        let base = chrono::NaiveDate::from_ymd_opt(2024, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_nanos_opt()
            .unwrap();
        let mut time = ArrayBuilder::new(vec![8], vec![8], data_type::int64(), i64::MIN)
            .dimension_names(Some(["time"]))
            .build(store.clone(), "/time")?;
        time.attributes_mut().insert(
            "units".into(),
            "nanoseconds since 1970-01-01 00:00:00".into(),
        );
        time.async_store_metadata().await?;
        time.async_store_array_subset(
            &time.subset_all(),
            &(0..8)
                .map(|i| base + i * 86_400_000_000_000 + 1)
                .collect::<Vec<_>>(),
        )
        .await?;
        for (name, values, units) in [
            ("latitude", vec![-1., 0., 1., 2.], "degrees_north"),
            ("longitude", vec![0., 1., 350., 359.], "degrees_east"),
        ] {
            let mut coord = ArrayBuilder::new(vec![4], vec![4], data_type::float64(), f64::NAN)
                .dimension_names(Some([name]))
                .build(store.clone(), &format!("/{name}"))?;
            coord.attributes_mut().insert("units".into(), units.into());
            coord.async_store_metadata().await?;
            coord
                .async_store_array_subset(&coord.subset_all(), &values)
                .await?;
        }
        let mut array = ArrayBuilder::new(vec![8, 4, 4], chunks, data_type::float32(), f32::NAN)
            .dimension_names(Some(["time", "latitude", "longitude"]))
            .build(store.clone(), "/precipitation")?;
        array
            .attributes_mut()
            .insert("units".into(), "m h**-1".into());
        array
            .attributes_mut()
            .insert("step_type".into(), "instant".into());
        array
            .attributes_mut()
            .insert("missing_value".into(), (-999.).into());
        array.async_store_metadata().await?;
        let mut values = (0..128).map(|i| i as f32 / 1000.).collect::<Vec<_>>();
        values[1] = f32::NAN;
        values[2] = -999.;
        array
            .async_store_array_subset(&array.subset_all(), &values)
            .await?;
        Ok(())
    }
    fn request() -> Request {
        let mut r = Request::new(
            Source::PardigNrt,
            DateRange::new("2024-01-01".parse().unwrap(), "2024-01-08".parse().unwrap()).unwrap(),
        );
        r.bbox = Some([-11., -1., 1., 2.]);
        r
    }
    #[test]
    fn both_layouts_match_exactly_and_keep_native_nanosecond_time_and_axes() -> Result<()> {
        let dir = directory();
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async {
            fixture(&dir.path().join("spatial"), vec![2, 4, 4]).await?;
            fixture(&dir.path().join("timeseries"), vec![8, 1, 1]).await?;
            let mut results = Vec::new();
            let mut costs = Vec::new();
            for name in ["spatial", "timeseries"] {
                let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
                    dir.path().join(name),
                )?));
                let p = plan(store, &request(), pardig_nrt::ROUTE).await?;
                costs.push(p.cost);
                let mut blocks = Vec::new();
                let count = read(p, dir.path(), &mut |b| {
                    blocks.push(b);
                    Ok(())
                })
                .await?;
                assert_eq!(count, if name == "spatial" { 4 } else { 16 });
                assert_eq!(blocks.len(), 1);
                results.push(blocks.remove(0));
            }
            assert_eq!(results[0].block, results[1].block);
            assert_eq!(results[0].dataset, results[1].dataset);
            assert_eq!(results[0].block.values[0], Some(0.));
            assert_eq!(results[0].block.values[1], None);
            assert_eq!(results[0].block.values[2], None);
            assert!(results[0].block.times[0].ends_with("000000001Z"));
            assert_eq!(results[0].block.axes[1].values, [0., 1., 350., 359.]);
            assert_eq!(costs[0], costs[1]);
            let mut tiny = request();
            tiny.bbox = Some([0., 0., 0.1, 0.1]);
            let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
                dir.path().join("timeseries"),
            )?));
            let ts = plan(store, &tiny, pardig_nrt::ROUTE).await?;
            let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
                dir.path().join("spatial"),
            )?));
            let maps = plan(store, &tiny, pardig_nrt::ROUTE).await?;
            assert!(ts.cost < maps.cost);
            let mut short = request();
            short.range.end = short.range.start;
            let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
                dir.path().join("timeseries"),
            )?));
            let ts = plan(store, &short, pardig_nrt::ROUTE).await?;
            let store = Arc::new(AsyncObjectStore::new(LocalFileSystem::new_with_prefix(
                dir.path().join("spatial"),
            )?));
            let maps = plan(store, &short, pardig_nrt::ROUTE).await?;
            assert!(maps.cost < ts.cost);
            Ok::<_, anyhow::Error>(())
        })?;
        let native = dir.path().join("spatial");
        let mut c = crate::store::Collection::create(dir.path().join("out"))?;
        let report = crate::acquisition::import_with_options(
            &mut c,
            &request(),
            &native,
            &dir.path().join("downloads"),
            &AcquisitionOptions::default(),
        )?;
        assert_eq!(report.samples, 8);
        assert_eq!(c.files(None)?.len(), 1);
        assert!(c.check()?.errors.is_empty());
        Ok(())
    }
    #[test]
    fn each_selected_cloud_data_chunk_is_requested_once() -> Result<()> {
        use std::io::BufRead;
        let dir = directory();
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(fixture(dir.path(), vec![8, 1, 1]))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let counts = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
        let records = counts.clone();
        let root = dir.path().to_path_buf();
        let server = thread::spawn(move || {
            for connection in listener.incoming() {
                let mut stream = connection.unwrap();
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let parts = line
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" || header.is_empty() {
                        break;
                    }
                }
                let path = parts[1].trim_start_matches('/');
                if parts[0] == "GET" {
                    *records.lock().unwrap().entry(path.to_owned()).or_default() += 1;
                }
                match std::fs::read(root.join(path)) {
                    Ok(body) => {
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .unwrap();
                        if parts[0] != "HEAD" {
                            stream.write_all(&body).unwrap();
                        }
                    }
                    Err(_) => {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                }
            }
        });
        let result = rt.block_on(async {
            let store = object_store::http::HttpBuilder::new()
                .with_url(format!("http://{address}"))
                .with_client_options(object_store::ClientOptions::new().with_allow_http(true))
                .build()?;
            let mut r = request();
            r.bbox = Some([0., 0., 0.1, 0.1]);
            let store = Arc::new(AsyncObjectStore::new(store));
            let p = plan(store.clone(), &r, pardig_nrt::ROUTE).await?;
            let definition = p.dataset.clone();
            let n = read(p, dir.path(), &mut |_| Ok(())).await?;
            assert_eq!(n, 1);
            assert_eq!(
                counts
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| key.starts_with("precipitation/c/"))
                    .map(|(_, n)| n)
                    .sum::<usize>(),
                1
            );
            counts.lock().unwrap().clear();
            // Exercise the generic reader used by ERA5 against the same HTTP store.
            let mut frames = 0;
            zarr::read_variable(
                store,
                "",
                "precipitation",
                &r,
                definition,
                zarr::TimePolicy::Utc,
                &mut |batch| {
                    frames += batch.block.times.len();
                    Ok(())
                },
            )
            .await?;
            assert_eq!(frames, 8);
            Ok::<_, anyhow::Error>(n)
        });
        stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(address);
        server.join().unwrap();
        assert_eq!(result?, 1);
        let counts = counts.lock().unwrap();
        let data = counts
            .iter()
            .filter(|(k, _)| k.starts_with("precipitation/c/"))
            .collect::<Vec<_>>();
        assert_eq!(data.len(), 1);
        assert_eq!(*data[0].1, 1);
        Ok(())
    }
}

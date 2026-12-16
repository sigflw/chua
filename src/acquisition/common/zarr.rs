//! Provider-independent reads of rectilinear numeric Zarr fields.
use crate::acquisition::{Batch, Request};
use crate::store::{Axis, Block, Dataset, TimeBasis};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use std::{collections::BTreeMap, ops::Range, sync::Arc};
use zarrs::{
    array::{Array, ArraySubset, data_type},
    storage::AsyncReadableStorageTraits,
};

/// The provider must declare whether otherwise unzoned CF epoch labels denote UTC.
#[derive(Clone, Copy)]
pub(crate) enum TimePolicy {
    Utc,
}

pub(crate) fn attribute<T: ?Sized>(array: &Array<T>, name: &str) -> Option<String> {
    array
        .attributes()
        .get(name)
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

pub(crate) type ChunkGroup = BTreeMap<usize, Vec<(usize, usize)>>;

pub(crate) fn regular_chunks<T: ?Sized>(array: &Array<T>) -> Result<Option<Vec<usize>>> {
    let metadata = serde_json::to_value(array.metadata())?;
    let grid = &metadata["chunk_grid"];
    if grid["name"] != "regular" {
        return Ok(None);
    }
    let shape = grid["configuration"]["chunk_shape"]
        .as_array()
        .context("missing regular chunk shape")?;
    ensure!(shape.len() == array.shape().len(), "invalid chunk rank");
    Ok(Some(
        shape
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|&n| n > 0)
                    .context("invalid chunk dimension")
            })
            .collect::<Result<_>>()?,
    ))
}

pub(crate) fn group_indices(indices: &[usize], chunk: usize) -> ChunkGroup {
    let mut groups = ChunkGroup::new();
    for (output, &source) in indices.iter().enumerate() {
        groups
            .entry(source / chunk)
            .or_default()
            .push((source, output));
    }
    groups
}

pub(crate) fn decoded_bytes(chunks: &[usize], width: usize) -> Option<usize> {
    chunks
        .iter()
        .try_fold(width, |bytes, n| bytes.checked_mul(*n))
}

/// Decode native numeric types without applying unit or scale conversions.
pub(crate) async fn numeric<T: ?Sized + AsyncReadableStorageTraits + 'static>(
    array: &Array<T>,
    subset: &ArraySubset,
) -> Result<Vec<f64>> {
    macro_rules! read {
        ($kind:ident,$ty:ty) => {
            if array.data_type() == &data_type::$kind() {
                return Ok(array
                    .async_retrieve_array_subset::<Vec<$ty>>(subset)
                    .await?
                    .into_iter()
                    .map(|v| v as f64)
                    .collect());
            }
        };
    }
    read!(float64, f64);
    read!(float32, f32);
    read!(int64, i64);
    read!(int32, i32);
    read!(int16, i16);
    read!(int8, i8);
    read!(uint64, u64);
    read!(uint32, u32);
    read!(uint16, u16);
    read!(uint8, u8);
    bail!("unsupported numeric Zarr type {}", array.data_type())
}

pub(crate) fn dimensions<T: ?Sized>(array: &Array<T>) -> Result<Vec<String>> {
    if let Some(names) = array.dimension_names() {
        return names
            .iter()
            .map(|n| n.clone().context("unnamed Zarr dimension"))
            .collect();
    }
    if let Some(names) = array
        .attributes()
        .get("_ARRAY_DIMENSIONS")
        .and_then(|v| v.as_array())
    {
        return names
            .iter()
            .map(|n| {
                n.as_str()
                    .map(str::to_owned)
                    .context("invalid _ARRAY_DIMENSIONS")
            })
            .collect();
    }
    ensure!(
        array.shape().is_empty(),
        "Zarr array requires dimension names"
    );
    Ok(vec![])
}
fn epoch(value: &str) -> Result<DateTime<Utc>> {
    let value = value.trim();
    for format in [
        "%Y-%m-%d %H:%M:%S%.f %:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%.f %:z",
    ] {
        if let Ok(t) = DateTime::parse_from_str(value, format) {
            return Ok(t.to_utc());
        }
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(&value.replace(' ', "T")) {
        return Ok(t.to_utc());
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(value.trim_end_matches(" UTC"), format) {
            return Ok(t.and_utc());
        }
    }
    Ok(NaiveDate::parse_from_str(value, "%Y-%m-%d")?
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc())
}
pub(crate) fn cf_times(
    values: &[f64],
    units: &str,
    calendar: &str,
    _policy: TimePolicy,
) -> Result<Vec<String>> {
    ensure!(
        ["standard", "gregorian", "proleptic_gregorian"].contains(&calendar),
        "unsupported CF calendar {calendar}"
    );
    let (unit, origin) = units
        .split_once(" since ")
        .context("time coordinate requires CF '<unit> since <epoch>' units")?;
    let nanos = match unit {
        "nanoseconds" | "nanosecond" | "ns" => 1.0,
        "microseconds" | "microsecond" | "us" => 1e3,
        "milliseconds" | "millisecond" | "ms" => 1e6,
        "seconds" | "second" | "s" => 1e9,
        "minutes" | "minute" => 60e9,
        "hours" | "hour" => 3600e9,
        "days" | "day" => 86400e9,
        _ => bail!("unsupported CF time unit {unit}"),
    };
    let origin = epoch(origin)?;
    values
        .iter()
        .map(|v| {
            let offset = v * nanos;
            ensure!(
                offset.is_finite() && offset >= i64::MIN as f64 && offset <= i64::MAX as f64,
                "CF time offset out of range"
            );
            let t = origin
                .checked_add_signed(Duration::nanoseconds(offset.round() as i64))
                .context("CF time overflow")?;
            Ok(t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
        })
        .collect()
}
pub(crate) fn cf_integer_times(values: &[i64], units: &str, calendar: &str) -> Result<Vec<String>> {
    ensure!(
        ["standard", "gregorian", "proleptic_gregorian"].contains(&calendar),
        "unsupported CF calendar {calendar}"
    );
    let (unit, origin) = units
        .split_once(" since ")
        .context("time coordinate requires CF units")?;
    let factor: i128 = match unit {
        "nanoseconds" | "nanosecond" | "ns" => 1,
        "microseconds" | "microsecond" | "us" => 1_000,
        "milliseconds" | "millisecond" | "ms" => 1_000_000,
        "seconds" | "second" | "s" => 1_000_000_000,
        "minutes" | "minute" => 60_000_000_000,
        "hours" | "hour" => 3_600_000_000_000,
        "days" | "day" => 86_400_000_000_000,
        _ => bail!("unsupported CF time unit {unit}"),
    };
    let origin = epoch(origin)?;
    values
        .iter()
        .map(|v| {
            let nanos = i128::from(*v) * factor;
            let seconds = i64::try_from(nanos.div_euclid(1_000_000_000))
                .context("CF time offset out of range")?;
            let duration = Duration::new(seconds, nanos.rem_euclid(1_000_000_000) as u32)
                .context("CF time offset out of range")?;
            let t = origin
                .checked_add_signed(duration)
                .context("CF time overflow")?;
            Ok(t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
        })
        .collect()
}
fn indices(values: &[f64], mut predicate: impl FnMut(f64) -> bool) -> Result<Vec<usize>> {
    ensure!(values.iter().all(|v| v.is_finite()), "nonfinite coordinate");
    let selected = values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| predicate(*v).then_some(i))
        .collect::<Vec<_>>();
    ensure!(
        !selected.is_empty(),
        "selection has no published coordinates"
    );
    Ok(selected)
}
fn bounds(indices: &[usize]) -> Range<u64> {
    *indices.first().unwrap() as u64..(*indices.last().unwrap() + 1) as u64
}

/// Read one variable, retaining native axis order except that time is emitted first.
/// Coordinates and values are never geographically rewritten. Selection alone uses
/// longitudes mapped into [-180,180]. Memory is capped at 16M source cells per frame;
/// emission is one time frame, with a stable complete selected set of numeric axes.
pub(crate) async fn read_variable<T: ?Sized + AsyncReadableStorageTraits + 'static>(
    store: Arc<T>,
    group: &str,
    variable: &str,
    request: &Request,
    mut dataset: Dataset,
    time_policy: TimePolicy,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let path = |name: &str| format!("{}/{}", group.trim_end_matches('/'), name);
    let array = Array::async_open(store.clone(), &path(variable)).await?;
    let dims = dimensions(&array)?;
    ensure!(
        dims.len() == array.shape().len(),
        "dimension count differs from shape"
    );
    let time_name = dims
        .iter()
        .find(|d| matches!(d.as_str(), "time" | "valid_time"))
        .map(String::as_str)
        .unwrap_or("time");
    let time = Array::async_open(store.clone(), &path(time_name)).await?;
    let units = attribute(&time, "units").unwrap_or_else(|| time.data_type().to_string());
    ensure!(
        time.attributes().get("scale_factor").is_none()
            && time.attributes().get("add_offset").is_none(),
        "packed time coordinates are unsupported"
    );
    let calendar = attribute(&time, "calendar").unwrap_or_else(|| "standard".into());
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
        cf_integer_times(
            &time
                .async_retrieve_array_subset::<Vec<i64>>(&time.subset_all())
                .await?,
            &units,
            &calendar,
        )?
    } else {
        cf_times(
            &numeric(&time, &time.subset_all()).await?,
            &units,
            &calendar,
            time_policy,
        )?
    };
    let time_dim = dims.iter().position(|d| d == time_name);
    ensure!(
        time_dim.is_some() || times.len() == 1,
        "field without a time dimension requires scalar time"
    );
    if let Some(i) = time_dim {
        ensure!(
            array.shape()[i] as usize == times.len(),
            "time coordinate length mismatch"
        );
    }
    let [west, south, east, north] = request
        .bbox
        .context("gridded Zarr acquisition requires bbox")?;
    let mut axes = vec![];
    let mut selection = vec![];
    let mut lat = false;
    let mut lon = false;
    for (i, name) in dims.iter().enumerate() {
        if Some(i) == time_dim {
            selection.push(vec![]);
            continue;
        }
        let coord = Array::async_open(store.clone(), &path(name)).await?;
        ensure!(
            coord.shape() == [array.shape()[i]],
            "coordinate {name} must be one dimensional"
        );
        ensure!(
            coord.attributes().get("scale_factor").is_none()
                && coord.attributes().get("add_offset").is_none(),
            "packed numeric coordinates are unsupported"
        );
        let values = numeric(&coord, &coord.subset_all()).await?;
        let units = attribute(&coord, "units").unwrap_or_else(|| "1".into());
        let selected = match name.as_str() {
            "latitude" | "lat" => {
                lat = true;
                indices(&values, |v| v >= south && v <= north)?
            }
            "longitude" | "lon" => {
                lon = true;
                indices(&values, |v| {
                    let x = (v + 180.).rem_euclid(360.) - 180.;
                    x >= west && x <= east
                })?
            }
            "level" | "pressure_level" | "isobaricInhPa" => {
                let factor = match units.as_str() {
                    "Pa" | "pascal" | "pascals" => 100.,
                    "hPa" | "millibars" | "millibar" | "mbar" => 1.,
                    _ => bail!("unsupported pressure coordinate unit {units}"),
                };
                let selected = indices(&values, |v| {
                    request.pressure_levels.is_empty()
                        || request
                            .pressure_levels
                            .iter()
                            .any(|p| (v - f64::from(*p) * factor).abs() < 1e-6)
                })?;
                for p in &request.pressure_levels {
                    ensure!(
                        selected
                            .iter()
                            .any(|i| (values[*i] - f64::from(*p) * factor).abs() < 1e-6),
                        "requested pressure level {p} hPa is unavailable"
                    );
                }
                selected
            }
            _ => bail!("unsupported numeric dimension {name}"),
        };
        axes.push(Axis {
            name: name.clone(),
            units,
            values: selected.iter().map(|i| values[*i]).collect(),
        });
        selection.push(selected);
    }
    ensure!(
        lat && lon,
        "field requires latitude and longitude dimensions"
    );
    let time_metadata = serde_json::to_value(time.metadata())?;
    if let Some(dtype) = time_metadata.get("data_type") {
        dataset
            .attributes
            .insert("source_time_data_type".into(), dtype.to_string());
    }
    let ticks = TimeBasis::OffsetTimestamps.keys(&times)?;
    ensure!(
        ticks.windows(2).all(|w| w[0] < w[1]),
        "Zarr time coordinates must be distinct and ascending"
    );
    dataset
        .attributes
        .insert("source_variable".into(), variable.into());
    dataset.units = attribute(&array, "units").context("field requires published units")?;
    dataset.time_basis = TimeBasis::OffsetTimestamps;
    dataset.attributes.insert("source_time_units".into(), units);
    dataset
        .attributes
        .insert("source_time_calendar".into(), calendar);
    for (k, v) in array.attributes() {
        dataset
            .attributes
            .insert(format!("source_{k}"), v.to_string());
    }
    let missing = ["_FillValue", "missing_value"]
        .iter()
        .filter_map(|key| array.attributes().get(*key))
        .flat_map(|v| v.as_array().cloned().unwrap_or_else(|| vec![v.clone()]))
        .filter_map(|v| v.as_f64())
        .collect::<Vec<_>>();
    let packing = |key: &str, default: f64| -> Result<f64> {
        array.attributes().get(key).map_or(Ok(default), |v| {
            v.as_f64()
                .filter(|v| v.is_finite())
                .context("invalid CF packing attribute")
        })
    };
    let scale = packing("scale_factor", 1.)?;
    let offset = packing("add_offset", 0.)?;
    let mut selected_times = Vec::new();
    for (i, label) in times.iter().enumerate() {
        if request
            .range
            .contains(NaiveDate::parse_from_str(&label[..10], "%Y-%m-%d")?)
        {
            selected_times.push(i);
        }
    }
    const MAX_CELLS: usize = 16 * 1024 * 1024;
    let spatial_cells = selection
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != time_dim)
        .try_fold(1usize, |n, (_, indices)| {
            n.checked_mul((bounds(indices).end - bounds(indices).start) as usize)
        })
        .context("Zarr spatial frame overflow")?;
    ensure!(
        spatial_cells <= MAX_CELLS,
        "Zarr spatial/level frame exceeds 16M cells; use a smaller bbox or fewer levels"
    );
    // One subset per intersecting time chunk when its native decode and its
    // selected f64 slab both fit. Singleton subsets preserve the scalar path.
    let chunk = regular_chunks(&array)?
        .and_then(|shape| {
            let dim = time_dim?;
            let bytes = decoded_bytes(&shape, array.data_type().fixed_size()?)?;
            (bytes <= MAX_CELLS * 8 && spatial_cells.checked_mul(shape[dim])? <= MAX_CELLS)
                .then_some(shape[dim])
        })
        .unwrap_or(1);
    for group in group_indices(&selected_times, chunk).into_values() {
        let first = group[0].0;
        let end = group.last().unwrap().0 + 1;
        let ranges = selection
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if Some(i) == time_dim {
                    first as u64..end as u64
                } else {
                    bounds(s)
                }
            })
            .collect::<Vec<_>>();
        let shape = ranges
            .iter()
            .map(|r| (r.end - r.start) as usize)
            .collect::<Vec<_>>();
        let cells = shape
            .iter()
            .try_fold(1usize, |n, s| n.checked_mul(*s))
            .context("Zarr selection size overflow")?;
        ensure!(
            cells <= 16 * 1024 * 1024,
            "Zarr spatial/level frame exceeds 16M cells; use a smaller bbox or fewer levels"
        );
        let raw = numeric(&array, &ArraySubset::new_with_ranges(&ranges)).await?;
        let mut strides = vec![1usize; shape.len()];
        for i in (0..shape.len().saturating_sub(1)).rev() {
            strides[i] = strides[i + 1] * shape[i + 1];
        }
        let frame = axes.iter().map(|a| a.values.len()).product::<usize>();
        for (ti, _) in group {
            let label = &times[ti];
            let mut values = Vec::with_capacity(frame);
            for out in 0..frame {
                let mut rest = out;
                let mut source = time_dim.map_or(0, |dim| (ti - first) * strides[dim]);
                for i in (0..dims.len()).rev() {
                    if Some(i) == time_dim {
                        continue;
                    }
                    let index = rest % selection[i].len();
                    rest /= selection[i].len();
                    source += (selection[i][index] - ranges[i].start as usize) * strides[i];
                }
                let v = raw[source];
                ensure!(!v.is_infinite(), "infinite Zarr measurement");
                let physical = if v.is_finite() && !missing.contains(&v) {
                    Some(v * scale + offset)
                } else {
                    None
                };
                ensure!(
                    physical.is_none_or(f64::is_finite),
                    "nonfinite unpacked Zarr measurement"
                );
                values.push(physical);
            }
            let block = Block {
                times: vec![label.clone()],
                axes: axes.clone(),
                values,
            };
            block.validate(&dataset.time_basis)?;
            emit(Batch {
                dataset: dataset.clone(),
                block,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{DateRange, Source};
    use icechunk::Repository;
    use zarrs::array::ArrayBuilder;
    use zarrs_icechunk::AsyncIcechunkStore;

    fn definition() -> Dataset {
        Dataset {
            id: "test".into(),
            provider: "test".into(),
            product: "test".into(),
            station: None,
            variable: "test".into(),
            units: "1".into(),
            statistic: "published".into(),
            time_basis: TimeBasis::OffsetTimestamps,
            attributes: Default::default(),
        }
    }
    fn request() -> Request {
        let date = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        let mut r = Request::new(Source::Ecmwf, DateRange::new(date, date).unwrap());
        r.bbox = Some([-11., -1., 1., 1.]);
        r.pressure_levels = vec![1000, 500];
        r
    }
    async fn array(
        store: Arc<AsyncIcechunkStore>,
        name: &str,
        shape: Vec<u64>,
        dims: &[&str],
        data: &[f64],
        units: &str,
    ) -> Result<Array<AsyncIcechunkStore>> {
        let chunks = shape.iter().map(|s| (*s).max(1)).collect::<Vec<_>>();
        let mut a = ArrayBuilder::new(shape, chunks, data_type::float64(), f64::NAN)
            .dimension_names(Some(dims.iter().copied()))
            .build(store, name)?;
        a.attributes_mut().insert("units".into(), units.into());
        a.async_store_metadata().await?;
        a.async_store_array_subset(&a.subset_all(), data).await?;
        Ok(a)
    }
    #[test]
    fn integer_cf_nanoseconds_and_spaced_offsets_are_exact() -> Result<()> {
        let values = [946684800000000001, 946684800000000002];
        assert_eq!(
            cf_integer_times(
                &values,
                "nanoseconds since 1970-01-01 00:00:00 +00:00",
                "standard"
            )?,
            vec![
                "2000-01-01T00:00:00.000000001Z",
                "2000-01-01T00:00:00.000000002Z"
            ]
        );
        assert_eq!(
            epoch("2000-01-01 03:00:00 +03:00")?,
            epoch("2000-01-01T00:00:00Z")?
        );
        assert!(cf_integer_times(&[0], "seconds since 2000-01-01", "360_day").is_err());
        Ok(())
    }
    #[test]
    fn local_store_crops_reorders_filters_pressure_and_unpacks_missing() -> Result<()> {
        tokio::runtime::Runtime::new()?.block_on(async {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs");
            std::fs::create_dir_all(&root)?;
            let dir = tempfile::tempdir_in(root)?;
            let repo =
                Repository::create(icechunk::new_local_filesystem_storage(dir.path()).await?)
                    .execute()
                    .await?;
            let store = Arc::new(AsyncIcechunkStore::new(
                repo.writable_session("main").await?,
            ));
            array(
                store.clone(),
                "/time",
                vec![2],
                &["time"],
                &[0., 24.],
                "hours since 2000-01-01",
            )
            .await?;
            array(
                store.clone(),
                "/lat",
                vec![3],
                &["lat"],
                &[2., 0., -2.],
                "degrees_north",
            )
            .await?;
            array(
                store.clone(),
                "/lon",
                vec![3],
                &["lon"],
                &[0., 350., 351.],
                "degrees_east",
            )
            .await?;
            array(
                store.clone(),
                "/level",
                vec![3],
                &["level"],
                &[100000., 75000., 50000.],
                "Pa",
            )
            .await?;
            // Native order lon,time,level,lat. Values encode independent indexes.
            let mut data = vec![];
            for x in 0..3 {
                for t in 0..2 {
                    for p in 0..3 {
                        for y in 0..3 {
                            data.push((1000 * x + 100 * t + 10 * p + y) as f64);
                        }
                    }
                }
            }
            data[1] = -999.;
            let mut field = array(
                store.clone(),
                "/field",
                vec![3, 2, 3, 3],
                &["lon", "time", "level", "lat"],
                &data,
                "K",
            )
            .await?;
            field
                .attributes_mut()
                .insert("missing_value".into(), (-999).into());
            field
                .attributes_mut()
                .insert("scale_factor".into(), 0.5.into());
            field
                .attributes_mut()
                .insert("add_offset".into(), 273.15.into());
            field.async_store_metadata().await?;
            let mut batches = vec![];
            read_variable(
                store.clone(),
                "",
                "field",
                &request(),
                definition(),
                TimePolicy::Utc,
                &mut |b| {
                    batches.push(b);
                    Ok(())
                },
            )
            .await?;
            assert_eq!(batches.len(), 1);
            let b = &batches[0];
            assert_eq!(b.block.times, ["2000-01-01T00:00:00Z"]);
            assert_eq!(
                b.block
                    .axes
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>(),
                ["lon", "level", "lat"]
            );
            assert_eq!(b.block.axes[0].values, [0., 350., 351.]);
            assert_eq!(b.block.axes[1].values, [100000., 50000.]);
            assert_eq!(b.block.axes[1].units, "Pa");
            assert_eq!(b.block.axes[2].values, [0.]);
            assert_eq!(
                b.block.values,
                [
                    None,
                    Some(283.65),
                    Some(773.65),
                    Some(783.65),
                    Some(1273.65),
                    Some(1283.65)
                ]
            );
            let mut both = request();
            both.range.end = both.range.start.succ_opt().unwrap();
            let mut grouped = vec![];
            read_variable(
                store.clone(),
                "",
                "field",
                &both,
                definition(),
                TimePolicy::Utc,
                &mut |batch| {
                    grouped.push(batch.block);
                    Ok(())
                },
            )
            .await?;
            assert_eq!(grouped.len(), 2);
            assert_eq!(grouped[0], b.block);
            let mut second = both;
            second.range.start = second.range.end;
            read_variable(
                store.clone(),
                "",
                "field",
                &second,
                definition(),
                TimePolicy::Utc,
                &mut |batch| {
                    assert_eq!(grouped[1], batch.block);
                    Ok(())
                },
            )
            .await?;
            // Scalar numpy datetime64, no time dimension in the field.
            let mut scalar = ArrayBuilder::new(
                vec![],
                Vec::<u64>::new(),
                data_type::numpy_datetime64(
                    zarrs::metadata_ext::data_type::NumpyTimeUnit::Nanosecond,
                    std::num::NonZeroU32::new(1).unwrap(),
                ),
                i64::MIN,
            )
            .build(store.clone(), "/time")?;
            scalar
                .attributes_mut()
                .insert("calendar".into(), "proleptic_gregorian".into());
            scalar.async_store_metadata().await?;
            scalar
                .async_store_array_subset(&scalar.subset_all(), &[946684800000000001i64])
                .await?;
            array(
                store.clone(),
                "/surface",
                vec![3, 3],
                &["lat", "lon"],
                &[1., 2., 3., 4., f64::NAN, 6., 7., 8., 9.],
                "m h**-1",
            )
            .await?;
            let mut scalar_batches = vec![];
            read_variable(
                store,
                "",
                "surface",
                &request(),
                definition(),
                TimePolicy::Utc,
                &mut |b| {
                    scalar_batches.push(b);
                    Ok(())
                },
            )
            .await?;
            assert_eq!(
                scalar_batches[0].block.times,
                ["2000-01-01T00:00:00.000000001Z"]
            );
            assert!(scalar_batches[0].dataset.attributes["source_time_data_type"].contains("ns"));
            assert_eq!(scalar_batches[0].block.values, [Some(4.), None, Some(6.)]);
            Ok(())
        })
    }
    use std::path::PathBuf;
}

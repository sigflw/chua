//! Provider-independent reads of rectilinear numeric Zarr fields.
use crate::{Batch, Request};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use chua_store::{Axis, Block, Dataset, TimeBasis};
use std::{ops::Range, sync::Arc};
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

fn dimensions<T: ?Sized>(array: &Array<T>) -> Result<Vec<String>> {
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
fn cf_times(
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
    dataset.variable = variable.into();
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
    for (ti, label) in times.iter().enumerate() {
        if !request
            .range
            .contains(NaiveDate::parse_from_str(&label[..10], "%Y-%m-%d")?)
        {
            continue;
        }
        let ranges = selection
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if Some(i) == time_dim {
                    ti as u64..ti as u64 + 1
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
        let mut values = Vec::with_capacity(frame);
        for out in 0..frame {
            let mut rest = out;
            let mut source = 0;
            for i in (0..dims.len()).rev() {
                if Some(i) == time_dim {
                    continue;
                }
                let index = rest % selection[i].len();
                rest /= selection[i].len();
                source += (selection[i][index] - ranges[i].start as usize) * strides[i];
            }
            let v = raw[source];
            values.push((v.is_finite() && !missing.contains(&v)).then_some(v));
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
    Ok(())
}

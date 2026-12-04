//! NetCDF-4 dimension-scale encoding adapted from mgb-ops's store/netcdf/schema.rs.
//! Readers use native HDF5 hyperslabs rather than materializing whole value arrays.
use super::{Axis, Block, Dataset, Selection, TimeBasis};
use anyhow::{Context, Result, ensure};
use rust_hdf5::{DatatypeMessage, H5Dataset, H5File};
use std::{collections::BTreeMap, path::Path};

fn file_text(file: &H5File, name: &str, value: &str) -> Result<()> {
    let bytes = value.as_bytes().to_vec();
    file.set_attr_typed(
        name,
        DatatypeMessage::FixedString {
            size: bytes.len().max(1).try_into()?,
            padding: 1,
            charset: 1,
        },
        if bytes.is_empty() { vec![0] } else { bytes },
    )?;
    Ok(())
}
fn text(dataset: &H5Dataset, name: &str, value: &str) -> Result<()> {
    let bytes = if value.is_empty() {
        vec![0]
    } else {
        value.as_bytes().to_vec()
    };
    dataset.set_attr_typed(
        name,
        DatatypeMessage::FixedString {
            size: bytes.len().try_into()?,
            padding: 1,
            charset: 1,
        },
        bytes,
    )?;
    Ok(())
}
fn scale(dataset: &H5Dataset, name: &str, id: usize) -> Result<()> {
    dataset.set_scale(Some(name))?;
    dataset
        .new_attr::<i32>()
        .create("_Netcdf4Dimid")?
        .write_numeric(&(id as i32))?;
    Ok(())
}
fn attach(dataset: &H5Dataset, scales: &[H5Dataset], ids: &[usize]) -> Result<()> {
    for (i, id) in ids.iter().enumerate() {
        dataset.attach_scale(i, &scales[*id])?;
    }
    dataset
        .new_attr::<i32>()
        .shape([ids.len()])
        .create("_Netcdf4Coordinates")?
        .write_array(&ids.iter().map(|v| *v as i32).collect::<Vec<_>>())?;
    Ok(())
}
pub(super) fn write(path: &Path, definition: &Dataset, block: &Block) -> Result<()> {
    let file = H5File::create(path)?;
    file_text(&file, "Conventions", "CF-1.10")?;
    file_text(&file, "dataset", &serde_json::to_string(definition)?)?;
    file_text(
        &file,
        "axes",
        &serde_json::to_string(
            &block
                .axes
                .iter()
                .map(|a| (&a.name, &a.units))
                .collect::<Vec<_>>(),
        )?,
    )?;
    let instant = matches!(definition.time_basis, TimeBasis::OffsetTimestamps);
    let dimension = if instant { "time" } else { "sample" };
    file_text(&file, "time_kind", definition.time_basis.kind())?;
    if let Some(zone) = definition.time_basis.timezone() {
        file_text(&file, "timezone", &zone.to_string())?;
    }
    let time = file
        .new_dataset::<i64>()
        .shape([block.times.len()])
        .create(dimension)?;
    let coordinates = if instant {
        definition.time_basis.keys(&block.times)?
    } else {
        (0..block.times.len())
            .map(i64::try_from)
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    time.write_raw(&coordinates)?;
    text(
        &time,
        "units",
        if instant {
            "nanoseconds since 1970-01-01 00:00:00 +00:00"
        } else {
            "1"
        },
    )?;
    scale(&time, dimension, 0)?;
    let mut scales = vec![time];
    for (i, axis) in block.axes.iter().enumerate() {
        let ds = file
            .new_dataset::<f64>()
            .shape([axis.values.len()])
            .create(&axis.name)?;
        ds.write_raw(&axis.values)?;
        text(&ds, "units", &axis.units)?;
        scale(&ds, &axis.name, i + 1)?;
        scales.push(ds);
    }
    let shape = block.shape();
    let mut chunk = shape.clone();
    chunk[0] = chunk[0].min(256);
    // Keep compressed chunks bounded even for large grids.
    for n in chunk.iter_mut().skip(1) {
        *n = (*n).min(64);
    }
    let values = file
        .new_dataset::<f64>()
        .shape(&shape)
        .chunk(&chunk)
        .deflate(2)
        .create("value")?;
    values.write_raw(
        &block
            .values
            .iter()
            .map(|v| v.unwrap_or(f64::NAN))
            .collect::<Vec<_>>(),
    )?;
    values
        .new_attr::<f64>()
        .create("_FillValue")?
        .write_numeric(&f64::NAN)?;
    text(&values, "units", &definition.units)?;
    text(&values, "coordinates", "time_label")?;
    let ids: Vec<_> = (0..shape.len()).collect();
    attach(&values, &scales, &ids)?;
    let valid = file
        .new_dataset::<u8>()
        .shape(&shape)
        .chunk(&chunk)
        .deflate(2)
        .create("valid")?;
    valid.write_raw(
        &block
            .values
            .iter()
            .map(|v| u8::from(v.is_some()))
            .collect::<Vec<_>>(),
    )?;
    attach(&valid, &scales, &ids)?;
    // Original labels retain source precision, offsets and date-only forms.
    let width = block.times.iter().map(|t| t.len()).max().unwrap().max(1);
    let labels = file
        .new_dataset::<u8>()
        .shape([block.times.len(), width])
        .datatype(DatatypeMessage::FixedString {
            size: 1,
            padding: 0,
            charset: 0,
        })
        .create("time_label")?;
    let mut bytes = vec![0u8; block.times.len() * width];
    for (i, t) in block.times.iter().enumerate() {
        bytes[i * width..i * width + t.len()].copy_from_slice(t.as_bytes());
    }
    labels.write_raw_bytes(&bytes)?;
    text(&labels, "_Encoding", "utf-8")?;
    let width_scale = file
        .new_dataset::<i32>()
        .shape([width])
        .create("label_width")?;
    scale(
        &width_scale,
        &format!("This is a netCDF dimension but not a netCDF variable. {width}"),
        scales.len(),
    )?;
    scales.push(width_scale);
    attach(&labels, &scales, &[0, scales.len() - 1])?;
    // The collection syncs this completed file once before publishing its index.
    file.close_no_sync()?;
    Ok(())
}
fn axis_declarations(file: &H5File) -> Result<Vec<(String, String)>> {
    Ok(serde_json::from_str(&file.attr("axes")?.read_string()?)?)
}
pub(super) fn definition(path: &Path) -> Result<Dataset> {
    let file = H5File::open(path)?;
    Ok(serde_json::from_str(&file.attr("dataset")?.read_string()?)?)
}
pub(super) fn axes(path: &Path) -> Result<Vec<Axis>> {
    let file = H5File::open(path)?;
    axis_declarations(&file)?
        .into_iter()
        .map(|(name, units)| {
            Ok(Axis {
                values: file.dataset(&name)?.read_numeric_as::<f64>()?,
                name,
                units,
            })
        })
        .collect()
}
fn source_labels(file: &H5File, definition: &Dataset) -> Result<(Vec<String>, Vec<i64>)> {
    let basis = &definition.time_basis;
    basis.validate()?;
    let labels = file.dataset("time_label")?;
    ensure!(
        labels.shape().len() == 2 && labels.shape()[1] > 0,
        "time_label must have a nonempty string-width dimension"
    );
    let width = labels.shape()[1];
    let label_bytes = labels.read_slice::<u8>(&[0, 0], &labels.shape())?;
    let all_times: Vec<String> = label_bytes
        .chunks(width)
        .map(|v| {
            String::from_utf8(v.iter().copied().take_while(|b| *b != 0).collect())
                .context("invalid source label encoding")
        })
        .collect::<Result<_>>()?;
    let ticks = basis.keys(&all_times)?;
    ensure!(
        ticks.windows(2).all(|w| w[0] < w[1]),
        "unordered native source labels"
    );
    let instant = matches!(basis, TimeBasis::OffsetTimestamps);
    let coordinate = file.dataset(if instant { "time" } else { "sample" })?;
    ensure!(
        coordinate.shape() == [all_times.len()],
        "time/sample coordinate shape disagrees with source labels"
    );
    if instant {
        ensure!(
            coordinate.read_numeric_as::<i64>()? == ticks,
            "instant time coordinate disagrees with source labels"
        );
    }
    Ok((all_times, ticks))
}
fn context_range(
    ticks: &[i64],
    basis: &TimeBasis,
    selection: &Selection,
    context: bool,
) -> Result<std::ops::Range<usize>> {
    let start = selection
        .start
        .as_deref()
        .map(|t| basis.key(t))
        .transpose()?
        .unwrap_or(i64::MIN);
    let end = selection
        .end
        .as_deref()
        .map(|t| basis.key(t))
        .transpose()?
        .unwrap_or(i64::MAX);
    ensure!(start <= end, "selection start is after end");
    let mut a = ticks.partition_point(|v| *v < start);
    let mut b = ticks.partition_point(|v| *v <= end);
    if context {
        a = a.saturating_sub(1);
        b = (b + 1).min(ticks.len());
    }
    Ok(a..b)
}
pub(super) fn labels_with_context(path: &Path, selection: &Selection) -> Result<Vec<String>> {
    let file = H5File::open(path)?;
    let definition: Dataset = serde_json::from_str(&file.attr("dataset")?.read_string()?)?;
    let (labels, ticks) = source_labels(&file, &definition)?;
    let range = context_range(&ticks, &definition.time_basis, selection, true)?;
    Ok(labels[range].to_vec())
}
pub(super) fn read(path: &Path, selection: &Selection) -> Result<Block> {
    read_inner(path, selection, false, None)
}
pub(super) fn read_context_window(
    path: &Path,
    selection: &Selection,
    window: std::ops::Range<usize>,
) -> Result<Block> {
    read_inner(path, selection, true, Some(window))
}
fn read_inner(
    path: &Path,
    selection: &Selection,
    context: bool,
    window: Option<std::ops::Range<usize>>,
) -> Result<Block> {
    let file = H5File::open(path)?;
    let definition: Dataset = serde_json::from_str(&file.attr("dataset")?.read_string()?)?;
    let (all_times, ticks) = source_labels(&file, &definition)?;
    let mut range = context_range(&ticks, &definition.time_basis, selection, context)?;
    if let Some(window) = window {
        ensure!(
            window.start <= window.end && window.end <= range.len(),
            "time slice outside source context"
        );
        range = (range.start + window.start)..(range.start + window.end);
    }
    let a = range.start;
    let b = range.end;
    let mut starts = vec![a];
    let mut counts = vec![b - a];
    let mut axes = Vec::new();
    let mut full_shape = vec![all_times.len()];
    let mut used = BTreeMap::new();
    for (name, units) in axis_declarations(&file)? {
        let ds = file.dataset(&name)?;
        ensure!(
            ds.shape().len() == 1,
            "numeric axis must be one dimensional"
        );
        let len = ds.shape()[0];
        full_shape.push(len);
        let range = selection.axes.get(&name).cloned().unwrap_or(0..len);
        ensure!(
            range.start <= range.end && range.end <= len,
            "slice outside axis {name}"
        );
        starts.push(range.start);
        counts.push(range.len());
        used.insert(name.clone(), ());
        axes.push(Axis {
            name,
            units,
            values: if range.is_empty() {
                Vec::new()
            } else {
                ds.read_slice::<f64>(&[range.start], &[range.len()])?
            },
        });
    }
    ensure!(
        selection.axes.keys().all(|k| used.contains_key(k)),
        "unknown selection axis"
    );
    let values = file.dataset("value")?;
    let valid = file.dataset("valid")?;
    ensure!(
        values.shape() == full_shape && valid.shape() == full_shape,
        "value/mask dimensions disagree with coordinates"
    );
    let times = all_times[a..b].to_vec();
    if counts.contains(&0) {
        return Ok(Block {
            times,
            axes,
            values: Vec::new(),
        });
    }
    let values = values.read_slice::<f64>(&starts, &counts)?;
    let valid = valid.read_slice::<u8>(&starts, &counts)?;
    ensure!(valid.iter().all(|v| *v <= 1), "invalid missing-value mask");
    ensure!(
        values.len() == counts.iter().product::<usize>() && valid.len() == values.len(),
        "values and missing-value mask do not match selected shape"
    );
    ensure!(
        values
            .iter()
            .zip(&valid)
            .all(|(v, ok)| *ok == 0 || v.is_finite()),
        "nonfinite value marked as present"
    );
    Ok(Block {
        times,
        axes,
        values: values
            .into_iter()
            .zip(valid)
            .map(|(v, ok)| if ok == 1 { Some(v) } else { None })
            .collect(),
    })
}

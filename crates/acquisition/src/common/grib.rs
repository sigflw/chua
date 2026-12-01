use crate::Batch;
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use chua_store::{Axis, Block, Dataset};
use std::{collections::BTreeMap, path::Path};
use terrio::{FloatReadOptions, Window, open_raster_lazy};
pub(crate) fn validate_bbox(b: [f64; 4]) -> Result<()> {
    ensure!(
        b.iter().all(|v| v.is_finite())
            && b[0] < b[2]
            && b[1] < b[3]
            && b[0] >= -180.0
            && b[2] <= 180.0
            && b[1] >= -90.0
            && b[3] <= 90.0,
        "invalid geographic bounding box"
    );
    Ok(())
}
pub(crate) fn bbox_key(b: [f64; 4]) -> String {
    b.map(|v| v.to_string()).join(",")
}

/// Read surface precipitation messages as published, retaining each accumulation start.
pub(crate) fn read(
    path: &Path,
    bbox: [f64; 4],
    name: &str,
    model: &str,
    units: &str,
    validate: fn(&[i64], &str) -> Result<()>,
) -> Result<Vec<Batch>> {
    validate_bbox(bbox)?;
    validate_grids(path)?;
    let mut raster = open_raster_lazy(path.to_str().context("non-UTF8 GRIB path")?)
        .map_err(anyhow::Error::msg)?;
    let gt = raster.geo_transform();
    ensure!(
        raster.crs().is_geographic()
            && gt.iter().all(|v| v.is_finite())
            && gt[1] > 0.0
            && gt[5] < 0.0
            && gt[2] == 0.0
            && gt[4] == 0.0,
        "expected a regular geographic GRIB grid"
    );
    let xs: Vec<_> = (0..raster.width())
        .filter(|i| {
            let x = gt[0] + (*i as f64 + 0.5) * gt[1];
            x >= bbox[0] && x <= bbox[2]
        })
        .collect();
    let ys: Vec<_> = (0..raster.height())
        .filter(|i| {
            let y = gt[3] + (*i as f64 + 0.5) * gt[5];
            y >= bbox[1] && y <= bbox[3]
        })
        .collect();
    ensure!(
        !xs.is_empty() && !ys.is_empty(),
        "crop does not intersect forecast grid"
    );
    let width = xs.len();
    let height = ys.len();
    let axes = vec![
        Axis {
            name: "latitude".into(),
            units: "degrees_north".into(),
            values: ys
                .iter()
                .map(|i| gt[3] + (*i as f64 + 0.5) * gt[5])
                .collect(),
        },
        Axis {
            name: "longitude".into(),
            units: "degrees_east".into(),
            values: xs
                .iter()
                .map(|i| gt[0] + (*i as f64 + 0.5) * gt[1])
                .collect(),
        },
    ];
    let metadata = raster.band_metadata().to_vec();
    let mut batches = Vec::new();
    for (index, band) in metadata.iter().enumerate() {
        let get = |name: &str| -> Result<&str> {
            band.items
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .with_context(|| format!("GRIB band missing {name}"))
        };
        let number = |name: &str| -> Result<i64> { Ok(get(name)?.parse()?) };
        let template = number("GRIB_PDS_PDTN")?;
        let assembled: Vec<i64> = get("GRIB_PDS_TEMPLATE_ASSEMBLED_VALUES")?
            .split_whitespace()
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()?;
        ensure!(
            template == 8
                && assembled.len() >= 29
                && assembled[7] == 1
                && assembled[12] == 255
                && assembled[23] == 1,
            "unsupported surface precipitation message"
        );
        validate(&assembled, get("GRIB_IDS")?)?;
        let cycle =
            DateTime::from_timestamp(number("GRIB_REF_TIME")?, 0).context("invalid GRIB cycle")?;
        let valid = DateTime::from_timestamp(number("GRIB_VALID_TIME")?, 0)
            .context("invalid GRIB valid time")?;
        let start = number("GRIB_FORECAST_SECONDS")?;
        let interval_start = cycle
            .checked_add_signed(chrono::Duration::try_seconds(start).context("invalid GRIB lead")?)
            .context("GRIB lead outside timestamp range")?;
        ensure!(
            start >= 0 && valid >= interval_start,
            "invalid GRIB interval"
        );
        let id = format!(
            "{name}/{model}/{}/start{start}/{}",
            cycle.format("%Y%m%dT%H%M%SZ"),
            bbox_key(bbox)
        );
        let values = raster
            .read_window_f64(
                Window::new(xs[0], ys[0], width, height),
                &FloatReadOptions {
                    bands: vec![index + 1],
                    ..Default::default()
                },
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            !values.iter().any(|v| v.is_infinite()),
            "infinite GRIB value"
        );
        let mut attributes = BTreeMap::new();
        attributes.insert("cycle".into(), cycle.to_rfc3339());
        attributes.insert("interval_start".into(), interval_start.to_rfc3339());
        batches.push(Batch {
            dataset: Dataset {
                id,
                provider: name.into(),
                product: model.into(),
                station: None,
                variable: "rain".into(),
                units: units.into(),
                statistic: "accumulation".into(),
                time_basis: chua_store::TimeBasis::OffsetTimestamps,
                attributes,
            },
            block: Block {
                times: vec![valid.to_rfc3339()],
                axes: axes.clone(),
                values: values
                    .into_iter()
                    .map(|v| v.is_finite().then_some(v))
                    .collect(),
            },
        });
    }
    ensure!(!batches.is_empty(), "no forecast messages");
    Ok(batches)
}

// Terrio exposes the first message's grid for all bands. Reject inconsistent grids
// before reading them; otherwise later messages could be placed on wrong coordinates.
fn validate_grids(path: &Path) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let mut offset = 0;
    let mut expected = None;
    while offset < bytes.len() {
        ensure!(
            bytes.len() - offset >= 20
                && &bytes[offset..offset + 4] == b"GRIB"
                && bytes[offset + 7] == 2,
            "expected GRIB2 message"
        );
        let size = usize::try_from(u64::from_be_bytes(
            bytes[offset + 8..offset + 16].try_into()?,
        ))?;
        let end = offset.checked_add(size).context("GRIB size overflow")?;
        ensure!(
            size >= 20 && end <= bytes.len() && &bytes[end - 4..end] == b"7777",
            "truncated GRIB2 message"
        );
        let mut p = offset + 16;
        let mut found = false;
        while p < end - 4 {
            ensure!(p + 5 <= end - 4, "truncated GRIB section");
            let n = u32::from_be_bytes(bytes[p..p + 4].try_into()?) as usize;
            ensure!(n >= 5 && n <= end - 4 - p, "invalid GRIB section length");
            if bytes[p + 4] == 3 {
                let grid = bytes[p..p + n].to_vec();
                if let Some(ref old) = expected {
                    ensure!(*old == grid, "GRIB message grids disagree");
                } else {
                    expected = Some(grid);
                }
                found = true;
            }
            p += n;
        }
        ensure!(found && p == end - 4, "missing GRIB grid section");
        offset = end;
    }
    ensure!(offset > 0, "empty GRIB file");
    Ok(())
}

/// One native GRIB field. Sections retain edition-specific identification, parameter,
/// level and statistical descriptors so routes can enforce their archive semantics.
#[derive(Debug)]
pub(crate) struct NativeField {
    pub edition: u8,
    pub discipline: u8,
    pub sections: BTreeMap<u8, Vec<u8>>,
    pub metadata: BTreeMap<String, String>,
    pub cycle: chrono::DateTime<chrono::Utc>,
    pub valid: chrono::DateTime<chrono::Utc>,
    pub axes: Vec<Axis>,
    pub values: Vec<Option<f64>>,
}

/// Read each physical message separately: terrio otherwise shares the first grid
/// across bands. `scratch` is the caller's ignored acquisition workspace.
pub(crate) fn read_native(path: &Path, bbox: [f64; 4], scratch: &Path) -> Result<Vec<NativeField>> {
    use std::io::Write;
    validate_bbox(bbox)?;
    let bytes = std::fs::read(path)?;
    let mut offset = 0;
    let mut fields = Vec::new();
    std::fs::create_dir_all(scratch)?;
    while offset < bytes.len() {
        let (size, edition, sections) = native_sections(&bytes[offset..])?;
        let mut file = tempfile::NamedTempFile::new_in(scratch)?;
        file.write_all(&bytes[offset..offset + size])?;
        let _scope = NativeUnits::new();
        let mut raster = open_raster_lazy(file.path().to_str().context("non-UTF8 GRIB path")?)
            .map_err(anyhow::Error::msg)?;
        let metadata = raster.band_metadata().to_vec();
        ensure!(metadata.len() == 1, "expected one field per GRIB message");
        let gt = raster.geo_transform();
        ensure!(
            raster.crs().is_geographic()
                && gt.iter().all(|v| v.is_finite())
                && gt[1] > 0.0
                && gt[5] < 0.0
                && gt[2] == 0.0
                && gt[4] == 0.0,
            "expected a regular geographic GRIB grid"
        );
        // Convert the published 0..360 longitudes only for geographic selection;
        // the stored coordinates remain exactly those supplied by the reader.
        let xs: Vec<_> = (0..raster.width())
            .filter(|i| {
                let x = gt[0] + (*i as f64 + 0.5) * gt[1];
                let x = if x > 180.0 { x - 360.0 } else { x };
                x >= bbox[0] && x <= bbox[2]
            })
            .collect();
        let ys: Vec<_> = (0..raster.height())
            .filter(|i| {
                let y = gt[3] + (*i as f64 + 0.5) * gt[5];
                y >= bbox[1] && y <= bbox[3]
            })
            .collect();
        ensure!(
            !xs.is_empty() && !ys.is_empty(),
            "crop does not intersect GRIB grid"
        );
        let first = *xs.iter().min().unwrap();
        let last = *xs.iter().max().unwrap();
        let width = last - first + 1;
        let values = raster
            .read_window_f64(
                Window::new(first, ys[0], width, ys.len()),
                &FloatReadOptions {
                    bands: vec![1],
                    ..Default::default()
                },
            )
            .map_err(anyhow::Error::msg)?;
        ensure!(
            !values.iter().any(|v| v.is_infinite()),
            "infinite GRIB value"
        );
        let metadata: BTreeMap<_, _> = metadata[0].items.iter().cloned().collect();
        let timestamp = |key: &str| -> Result<_> {
            let seconds = metadata
                .get(key)
                .with_context(|| format!("missing {key}"))?
                .parse()?;
            DateTime::from_timestamp(seconds, 0).context("invalid GRIB timestamp")
        };
        fields.push(NativeField {
            edition,
            discipline: if edition == 2 { bytes[offset + 6] } else { 0 },
            sections,
            cycle: timestamp("GRIB_REF_TIME")?,
            valid: timestamp("GRIB_VALID_TIME")?,
            metadata,
            axes: vec![
                Axis {
                    name: "latitude".into(),
                    units: "degrees_north".into(),
                    values: ys
                        .iter()
                        .map(|i| gt[3] + (*i as f64 + 0.5) * gt[5])
                        .collect(),
                },
                Axis {
                    name: "longitude".into(),
                    units: "degrees_east".into(),
                    values: xs
                        .iter()
                        .map(|i| gt[0] + (*i as f64 + 0.5) * gt[1])
                        .collect(),
                },
            ],
            values: ys
                .iter()
                .enumerate()
                .flat_map(|(row, _)| xs.iter().map(move |x| row * width + x - first))
                .map(|i| values[i].is_finite().then_some(values[i]))
                .collect(),
        });
        offset += size;
    }
    ensure!(!fields.is_empty(), "empty GRIB file");
    Ok(fields)
}

// GRIB unit conversion is a reader option captured at open time. The thread-local
// scope is restored on every return path, including errors and unwinding.
struct NativeUnits;
impl NativeUnits {
    fn new() -> Self {
        terrio::config::push_scope(std::collections::HashMap::from([(
            "GRIB_NORMALIZE_UNITS".into(),
            Some("NO".into()),
        )]));
        Self
    }
}
impl Drop for NativeUnits {
    fn drop(&mut self) {
        terrio::config::pop_scope();
    }
}

fn native_sections(bytes: &[u8]) -> Result<(usize, u8, BTreeMap<u8, Vec<u8>>)> {
    ensure!(
        bytes.len() >= 12 && &bytes[..4] == b"GRIB",
        "expected GRIB message"
    );
    let edition = bytes[7];
    let size = match edition {
        1 => ((bytes[4] as usize) << 16) | ((bytes[5] as usize) << 8) | bytes[6] as usize,
        2 => {
            ensure!(bytes.len() >= 20, "truncated GRIB2 header");
            usize::try_from(u64::from_be_bytes(bytes[8..16].try_into()?))?
        }
        _ => anyhow::bail!("unsupported GRIB edition {edition}"),
    };
    ensure!(
        size >= 12 && size <= bytes.len() && &bytes[size - 4..size] == b"7777",
        "truncated GRIB message"
    );
    let mut sections = BTreeMap::new();
    let mut p = if edition == 1 { 8 } else { 16 };
    if edition == 1 {
        let length =
            |p: usize| -> Result<usize> {
                ensure!(p + 3 <= size - 4, "truncated GRIB1 section");
                Ok(((bytes[p] as usize) << 16)
                    | ((bytes[p + 1] as usize) << 8)
                    | bytes[p + 2] as usize)
            };
        let n = length(p)?;
        ensure!(
            n >= 28 && p + n <= size - 4,
            "invalid GRIB1 product section"
        );
        let flags = bytes[p + 7];
        sections.insert(1, bytes[p..p + n].to_vec());
        p += n;
        for number in [2, 3, 4] {
            if (number == 2 && flags & 128 == 0) || (number == 3 && flags & 64 == 0) {
                continue;
            }
            let n = length(p)?;
            ensure!(n >= 3 && n <= size - 4 - p, "invalid GRIB1 section length");
            sections.insert(number, bytes[p..p + n].to_vec());
            p += n;
        }
    } else {
        while p < size - 4 {
            ensure!(p + 5 <= size - 4, "truncated GRIB2 section");
            let n = u32::from_be_bytes(bytes[p..p + 4].try_into()?) as usize;
            ensure!(n >= 5 && n <= size - 4 - p, "invalid GRIB2 section length");
            ensure!(
                sections
                    .insert(bytes[p + 4], bytes[p..p + n].to_vec())
                    .is_none(),
                "multiple fields in one GRIB2 message are unsupported"
            );
            p += n;
        }
    }
    ensure!(p == size - 4, "invalid GRIB message length");
    Ok((size, edition, sections))
}

//! Native precipitation grids. No deaccumulation, hourly aggregation or unit conversion.
use crate::{Batch, ForecastProvider};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use chua_store::{Axis, Block, Dataset};
use std::{collections::BTreeMap, path::Path};
use terrio::{FloatReadOptions, Window, open_raster_lazy};

pub fn imerg(path: &Path, time: DateTime<Utc>, bbox: [f64; 4]) -> Result<Batch> {
    validate_bbox(bbox)?;
    let field = crate::imerg::read_imerg_granule(path, bbox).map_err(anyhow::Error::msg)?;
    let id = format!("nasa/imerg-early/precipitation_rate/{}", bbox_key(bbox));
    let mut attributes = BTreeMap::new();
    attributes.insert("interval_seconds".into(), "1800".into());
    attributes.insert("timestamp_position".into(), "interval_start".into());
    Ok(Batch {
        dataset: Dataset {
            id,
            provider: "nasa".into(),
            product: "imerg-early-v07".into(),
            station: None,
            variable: "precipitation_rate".into(),
            units: "mm/hr".into(),
            statistic: "mean".into(),
            time_basis: "UTC".into(),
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
fn bbox_key(b: [f64; 4]) -> String {
    b.map(|v| v.to_string()).join(",")
}

/// Read surface precipitation messages as published, retaining each accumulation start.
pub fn forecast(path: &Path, provider: ForecastProvider, bbox: [f64; 4]) -> Result<Vec<Batch>> {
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
        let units = match provider {
            ForecastProvider::Ecmwf => {
                ensure!(
                    assembled[0] == 1
                        && assembled[1] == 193
                        && get("GRIB_IDS")?.contains("CENTER=98("),
                    "unexpected ECMWF parameter"
                );
                "m"
            }
            ForecastProvider::Noaa => {
                ensure!(
                    assembled[0] == 1
                        && assembled[1] == 8
                        && get("GRIB_IDS")?.contains("CENTER=7("),
                    "unexpected NOAA parameter"
                );
                "kg m^-2"
            }
        };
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
        let (name, model) = match provider {
            ForecastProvider::Ecmwf => ("ecmwf", "ifs"),
            ForecastProvider::Noaa => ("noaa", "gfs"),
        };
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
                time_basis: "UTC".into(),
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

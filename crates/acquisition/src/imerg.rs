use std::{collections::BTreeMap, path::Path};

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::Url;
use rust_hdf5::{
    H5Dataset, H5File, LinkClass, StorageLayout, format::messages::datatype::IeeeFormat,
};
use serde::Deserialize;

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

pub fn imerg_catalog(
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

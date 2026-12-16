use crate::acquisition::Batch;
use crate::store::{Axis, Block, Dataset};
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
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
    let _scope = NativeUnits::new();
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
            let selected = if x > 180.0 { x - 360.0 } else { x };
            selected + gt[1] / 2.0 >= bbox[0] && selected - gt[1] / 2.0 <= bbox[2]
        })
        .collect();
    let ys: Vec<_> = (0..raster.height())
        .filter(|i| {
            let y = gt[3] + (*i as f64 + 0.5) * gt[5];
            y - gt[5] / 2.0 >= bbox[1] && y + gt[5] / 2.0 <= bbox[3]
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
                && assembled[21] == 1
                && assembled[23] == 1
                && assembled[25] == 1
                && assembled[9] == 1,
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
            start >= 0
                && valid >= interval_start
                && assembled[26].checked_mul(3600) == Some((valid - interval_start).num_seconds()),
            "invalid GRIB interval"
        );
        let id = format!(
            "{name}/{model}/{}/start{start}/{}",
            cycle.format("%Y%m%dT%H%M%SZ"),
            bbox_key(bbox)
        );
        // A signed crop can select two native longitude runs around Greenwich.
        // Read only those runs, retaining the decoder's native coordinate order.
        let mut values = vec![0.0; width * height];
        let mut start = 0;
        while start < width {
            let mut end = start + 1;
            while end < width && xs[end] == xs[end - 1] + 1 {
                end += 1;
            }
            let run_width = end - start;
            let run = raster
                .read_window_f64(
                    Window::new(xs[start], ys[0], run_width, height),
                    &FloatReadOptions {
                        bands: vec![index + 1],
                        ..Default::default()
                    },
                )
                .map_err(anyhow::Error::msg)?;
            for row in 0..height {
                values[row * width + start..row * width + end]
                    .copy_from_slice(&run[row * run_width..(row + 1) * run_width]);
            }
            start = end;
        }
        ensure!(
            !values.iter().any(|v| v.is_infinite()),
            "infinite GRIB value"
        );
        let mut attributes = BTreeMap::new();
        attributes.insert("cycle".into(), cycle.to_rfc3339());
        attributes.insert("interval_start".into(), interval_start.to_rfc3339());
        attributes.insert("longitude_spacing_degrees".into(), gt[1].to_string());
        attributes.insert("latitude_spacing_degrees".into(), (-gt[5]).to_string());
        batches.push(Batch {
            dataset: Dataset {
                id,
                provider: name.into(),
                product: model.into(),
                station: None,
                variable: "precipitation".into(),
                units: units.into(),
                statistic: "accumulation".into(),
                time_basis: crate::store::TimeBasis::OffsetTimestamps,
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
    use std::io::{Read, Seek, SeekFrom};
    let mut input = std::fs::File::open(path)?;
    let length = input.metadata()?.len();
    let mut offset = 0u64;
    let mut expected = None;
    while offset < length {
        ensure!(length - offset >= 20, "truncated GRIB2 message");
        let mut header = [0u8; 16];
        input.read_exact(&mut header)?;
        ensure!(
            &header[..4] == b"GRIB" && header[7] == 2 && header[6] == 0,
            "expected meteorological GRIB2 message"
        );
        let size = u64::from_be_bytes(header[8..16].try_into()?);
        let end = offset
            .checked_add(size)
            .filter(|end| size >= 20 && *end <= length)
            .context("invalid GRIB2 message size")?;
        let trailer = end - 4;
        let mut position = offset + 16;
        let mut grid = None;
        let mut fields = 0usize;
        let mut previous = 0u8;
        let mut seen = 0u8;
        while position < trailer {
            ensure!(trailer - position >= 5, "truncated GRIB2 section header");
            let mut section_header = [0u8; 5];
            input.read_exact(&mut section_header)?;
            let size = u64::from(u32::from_be_bytes(section_header[..4].try_into()?));
            let section = section_header[4];
            let next = position
                .checked_add(size)
                .filter(|next| size >= 5 && *next <= trailer)
                .context("invalid GRIB2 section length")?;
            ensure!(
                (1..=7).contains(&section) && section > previous,
                "unsupported GRIB2 section ordering or multi-field message"
            );
            previous = section;
            seen |= 1 << section;
            if section == 3 {
                ensure!(
                    (14..=1_048_576).contains(&size),
                    "invalid GRIB2 grid section length"
                );
                let mut bytes = vec![0; size as usize];
                bytes[..5].copy_from_slice(&section_header);
                input.read_exact(&mut bytes[5..])?;
                ensure!(
                    u16::from_be_bytes([bytes[12], bytes[13]]) == 0,
                    "unsupported forecast grid template"
                );
                grid = Some(bytes);
            } else {
                input.seek(SeekFrom::Start(next))?;
            }
            if section == 7 {
                fields += 1;
            }
            position = next;
        }
        let mut marker = [0u8; 4];
        input.read_exact(&mut marker)?;
        ensure!(
            &marker == b"7777" && fields == 1 && previous == 7 && seen & 0b1111_1010 == 0b1111_1010,
            "invalid GRIB2 trailer or field"
        );
        let grid = grid.context("missing GRIB2 grid section")?;
        if let Some(ref old) = expected {
            ensure!(*old == grid, "GRIB message grids disagree");
        } else {
            expected = Some(grid);
        }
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
#[cfg(test)]
pub(crate) fn read_native(path: &Path, bbox: [f64; 4], scratch: &Path) -> Result<Vec<NativeField>> {
    let mut fields = Vec::new();
    visit_native(path, bbox, scratch, &mut |field| {
        fields.push(field);
        Ok(())
    })?;
    Ok(fields)
}

pub(crate) fn visit_native(
    path: &Path,
    bbox: [f64; 4],
    scratch: &Path,
    emit: &mut dyn FnMut(NativeField) -> Result<()>,
) -> Result<()> {
    use std::io::{BufRead, Read, Write};
    validate_bbox(bbox)?;
    let mut input = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut count = 0;
    std::fs::create_dir_all(scratch)?;
    while !input.fill_buf()?.is_empty() {
        let mut header = [0u8; 16];
        input
            .read_exact(&mut header[..8])
            .context("truncated GRIB header")?;
        ensure!(&header[..4] == b"GRIB", "expected GRIB message");
        let (size, header_len) = match header[7] {
            1 => (
                ((header[4] as usize) << 16) | ((header[5] as usize) << 8) | header[6] as usize,
                8,
            ),
            2 => {
                input.read_exact(&mut header[8..])?;
                (
                    usize::try_from(u64::from_be_bytes(header[8..16].try_into()?))?,
                    16,
                )
            }
            n => anyhow::bail!("unsupported GRIB edition {n}"),
        };
        ensure!(
            (header_len + 4..=512 * 1024 * 1024).contains(&size),
            "invalid or oversized GRIB message"
        );
        let mut bytes = vec![0; size];
        bytes[..header_len].copy_from_slice(&header[..header_len]);
        input
            .read_exact(&mut bytes[header_len..])
            .context("truncated GRIB message")?;
        let (_, edition, sections) = native_sections(&bytes)?;
        let constant = if edition == 1 {
            grib1_constant(&sections)?
        } else {
            None
        };
        let mut file = tempfile::NamedTempFile::new_in(scratch)?;
        file.write_all(&bytes)?;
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
        emit(NativeField {
            edition,
            discipline: if edition == 2 { bytes[6] } else { 0 },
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
                .map(|i| values[i].is_finite().then(|| constant.unwrap_or(values[i])))
                .collect(),
        })?;
        count += 1;
    }
    ensure!(count > 0, "empty GRIB file");
    Ok(())
}

// A zero-bit simple-packed GRIB1 field stores only R / 10^D. The pinned
// terrio decoder incorrectly also multiplies R by 2^E for this case. Decode
// the native constant directly, preserving the reader's independent bitmap mask.
fn grib1_constant(sections: &BTreeMap<u8, Vec<u8>>) -> Result<Option<f64>> {
    let pds = sections.get(&1).context("missing GRIB1 product section")?;
    let bds = sections.get(&4).context("missing GRIB1 data section")?;
    ensure!(
        pds.len() >= 28 && bds.len() >= 11,
        "truncated GRIB1 packing metadata"
    );
    if bds[3] & 0xc0 != 0 || bds[10] != 0 {
        return Ok(None);
    }
    let bits = u32::from_be_bytes(bds[6..10].try_into()?);
    let sign = if bits & 0x80000000 == 0 { 1.0 } else { -1.0 };
    let reference = sign * f64::from(bits & 0x00ffffff) / 16777216.0
        * 16f64.powi(((bits >> 24) & 0x7f) as i32 - 64);
    let scale = u16::from_be_bytes(pds[26..28].try_into()?);
    let decimal = i32::from(scale & 0x7fff) * if scale & 0x8000 == 0 { 1 } else { -1 };
    let value = reference / 10f64.powi(decimal);
    ensure!(value.is_finite(), "nonfinite native GRIB1 constant");
    Ok(Some(value))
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarsLabel {
    pub class: u16,
    pub kind: u16,
    pub stream: u16,
    pub expver: String,
}
#[derive(Debug)]
pub(crate) struct NativeDescriptor {
    /// GRIB1: table/parameter; GRIB2: discipline/category/parameter.
    pub parameter: String,
    pub level_type: u8,
    pub level: f64,
    /// GRIB2 second fixed surface, or GRIB1 type112's second depth (cm).
    pub second_level_type: Option<u8>,
    pub second_level: Option<f64>,
    pub pressure_hpa: Option<f64>,
    pub statistic: &'static str,
    pub interval_start: Option<chrono::DateTime<chrono::Utc>>,
    pub mars: Option<MarsLabel>,
}
impl NativeField {
    pub fn descriptor(&self) -> Result<NativeDescriptor> {
        let section = |number| {
            self.sections
                .get(&number)
                .context("missing GRIB identification/product section")
        };
        let (
            parameter,
            level_type,
            level,
            second_level_type,
            second_level,
            pressure_hpa,
            statistic,
            interval_start,
            mars,
        ) = if self.edition == 1 {
            let p = section(1)?;
            ensure!(p.len() >= 28, "short GRIB1 product section");
            let layer = p[9] == 112;
            let level = if layer {
                f64::from(p[10])
            } else {
                f64::from(u16::from_be_bytes([p[10], p[11]]))
            };
            let (statistic, interval) = match p[20] {
                0 | 1 | 10 => ("instantaneous", None),
                2 => ("interval", Some(p[18] as i64)),
                3 => ("mean", Some(p[18] as i64)),
                4 => ("accumulation", Some(p[18] as i64)),
                5 => ("difference", Some(p[18] as i64)),
                n => anyhow::bail!("unsupported GRIB1 time range indicator {n}"),
            };
            let start = interval
                .map(|n| add_grib1_time(self.cycle, n, p[17]))
                .transpose()?;
            let mars = if p[4] == 98 && p.len() >= 49 && p[40] != 0 {
                Some(MarsLabel {
                    class: p[41] as u16,
                    kind: p[42] as u16,
                    stream: u16::from_be_bytes([p[43], p[44]]),
                    expver: String::from_utf8(p[45..49].to_vec())?,
                })
            } else {
                None
            };
            (
                format!("{}/{}", p[3], p[8]),
                p[9],
                level,
                layer.then_some(p[9]),
                layer.then_some(f64::from(p[11])),
                (p[9] == 100).then_some(level),
                statistic,
                start,
                mars,
            )
        } else {
            let ids = section(1)?;
            let p = section(4)?;
            ensure!(
                ids.len() >= 21 && p.len() >= 34,
                "short GRIB2 product section"
            );
            let template = u16::from_be_bytes([p[7], p[8]]);
            let scaled = |scale: u8, value: &[u8]| {
                let scale = if scale & 128 != 0 {
                    -((scale & 127) as i32)
                } else {
                    scale as i32
                };
                u32::from_be_bytes(value.try_into().unwrap()) as f64 * 10f64.powi(-scale)
            };
            let level = if p[23..28].iter().all(|v| *v == 255) {
                0.0
            } else {
                scaled(p[23], &p[24..28])
            };
            ensure!(
                p[28] == 255 || (p[22] == 1 && p[28] == 8) || (p[22] == 106 && p[28] == 106),
                "unsupported GRIB layer bounds"
            );
            let second_level_type = (p[28] != 255).then_some(p[28]);
            let second_level = if p[28] == 255 || p[29..34].iter().all(|v| *v == 255) {
                None
            } else {
                Some(scaled(p[29], &p[30..34]))
            };
            if p[22] == 106 && p[28] == 106 {
                ensure!(
                    p[23] != 255 && second_level.is_some(),
                    "soil layer requires explicit depth bounds"
                );
            }
            let (statistic, start) = match template {
                0 => ("instantaneous", None),
                8 => {
                    ensure!(
                        p.len() >= 58 && p[41] == 1,
                        "unsupported GRIB2 statistical ranges"
                    );
                    let statistic = match p[46] {
                        0 => "mean",
                        1 => "accumulation",
                        2 => "maximum",
                        3 => "minimum",
                        4 => "difference",
                        n => anyhow::bail!("unsupported GRIB2 statistical process {n}"),
                    };
                    let lead = u32::from_be_bytes(p[18..22].try_into()?) as i64;
                    (statistic, Some(add_grib_time(self.cycle, lead, p[17])?))
                }
                n => anyhow::bail!("unsupported GRIB2 product template {n}"),
            };
            let mars = if u16::from_be_bytes([ids[5], ids[6]]) == 98 {
                self.sections
                    .get(&2)
                    .filter(|p| p.len() >= 17 && p[5..7] != [0, 0])
                    .map(|p| -> Result<_> {
                        Ok(MarsLabel {
                            class: u16::from_be_bytes([p[7], p[8]]),
                            kind: u16::from_be_bytes([p[9], p[10]]),
                            stream: u16::from_be_bytes([p[11], p[12]]),
                            expver: String::from_utf8(p[13..17].to_vec())?,
                        })
                    })
                    .transpose()?
            } else {
                None
            };
            (
                format!("{}/{}/{}", self.discipline, p[9], p[10]),
                p[22],
                level,
                second_level_type,
                second_level,
                (p[22] == 100).then_some(level / 100.0),
                statistic,
                start,
                mars,
            )
        };
        if let Some(start) = interval_start {
            ensure!(start <= self.valid, "invalid GRIB interval");
        }
        Ok(NativeDescriptor {
            parameter,
            level_type,
            level,
            second_level_type,
            second_level,
            pressure_hpa,
            statistic,
            interval_start,
            mars,
        })
    }
}
fn add_grib1_time(
    time: chrono::DateTime<chrono::Utc>,
    n: i64,
    unit: u8,
) -> Result<chrono::DateTime<chrono::Utc>> {
    match unit {
        13 | 14 | 254 => {
            let seconds = match unit {
                13 => 900,
                14 => 1800,
                _ => 1,
            };
            time.checked_add_signed(chrono::Duration::seconds(
                n.checked_mul(seconds).context("GRIB time overflow")?,
            ))
            .context("GRIB time outside timestamp range")
        }
        _ => add_grib_time(time, n, unit),
    }
}
fn add_grib_time(
    time: chrono::DateTime<chrono::Utc>,
    n: i64,
    unit: u8,
) -> Result<chrono::DateTime<chrono::Utc>> {
    let seconds = match unit {
        0 => 60,
        1 => 3600,
        2 => 86400,
        10 => 10800,
        11 => 21600,
        12 => 43200,
        13 => 1,
        n => anyhow::bail!("unsupported GRIB time unit {n}"),
    };
    time.checked_add_signed(chrono::Duration::seconds(
        n.checked_mul(seconds).context("GRIB time overflow")?,
    ))
    .context("GRIB time outside timestamp range")
}

#[cfg(test)]
mod native_tests {
    use super::*;
    fn root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
    }
    fn scratch() -> tempfile::TempDir {
        let path = root().join("runs/grib-tests");
        std::fs::create_dir_all(&path).unwrap();
        tempfile::tempdir_in(path).unwrap()
    }
    #[test]
    fn native_editions_retain_kelvin_and_restore_reader_options() {
        let scratch = scratch();
        for (name, value) in [
            ("regular_ll_sfc_grib1", 1.0),
            ("regular_ll_sfc_grib2", 273.1499938964844),
        ] {
            let path = root().join(format!("tests/fixtures/ecmwf/{name}.grib"));
            let before = terrio::config::get("GRIB_NORMALIZE_UNITS");
            let fields = read_native(&path, [-1.0, -1.0, 31.0, 61.0], scratch.path()).unwrap();
            assert_eq!(terrio::config::get("GRIB_NORMALIZE_UNITS"), before);
            assert_eq!(fields[0].metadata["GRIB_UNIT"], "[K]");
            assert!(
                fields[0].values.iter().all(|v| *v == Some(value)),
                "{name}: {:?}",
                &fields[0].values[..3]
            );
            assert_eq!(fields[0].cycle.to_rfc3339(), "2007-03-23T12:00:00+00:00");
        }
    }
    #[test]
    fn native_constant_uses_decimal_scale_without_binary_scale() {
        let scratch = scratch();
        let template =
            std::fs::read(root().join("tests/fixtures/ecmwf/regular_ll_sfc_grib1.grib")).unwrap();
        for (scale, expected) in [(1u16, 0.1), (0x8001, 10.0)] {
            let mut bytes = template.clone();
            bytes[34..36].copy_from_slice(&scale.to_be_bytes());
            let path = scratch.path().join(format!("scale{scale}.grib"));
            std::fs::write(&path, bytes).unwrap();
            let fields = read_native(&path, [-1.0, -1.0, 31.0, 61.0], scratch.path()).unwrap();
            assert!(
                fields[0]
                    .values
                    .iter()
                    .all(|value| *value == Some(expected))
            );
        }
    }
    #[test]
    fn surface_to_atmosphere_column_is_a_supported_native_layer() {
        let scratch = scratch();
        let mut fields = read_native(
            &root().join("tests/fixtures/ecmwf/regular_ll_sfc_grib2.grib"),
            [-1.0, -1.0, 31.0, 61.0],
            scratch.path(),
        )
        .unwrap();
        let field = &mut fields[0];
        let product = field.sections.get_mut(&4).unwrap();
        product[22] = 1;
        product[23..28].fill(255);
        product[28] = 8;
        product[29..34].fill(255);
        let descriptor = field.descriptor().unwrap();
        assert_eq!(descriptor.level_type, 1);
        assert_eq!(descriptor.statistic, "instantaneous");
        field.sections.get_mut(&4).unwrap()[28] = 100;
        assert!(field.descriptor().is_err());
    }
    #[test]
    fn bitmap_missing_values_are_none_in_both_editions() {
        let scratch = scratch();
        for edition in [1, 2] {
            let mut bytes = std::fs::read(root().join(format!(
                "tests/fixtures/ecmwf/regular_ll_sfc_grib{edition}.grib"
            )))
            .unwrap();
            if edition == 1 {
                bytes[15] |= 64;
                let mut bitmap = vec![0, 0, 68, 0, 0, 0];
                bitmap.extend([255; 62]);
                bitmap[6] = 127;
                bytes.splice(92..92, bitmap);
                let n = bytes.len() as u32;
                bytes[4..7].copy_from_slice(&n.to_be_bytes()[1..]);
            } else {
                let mut bitmap = vec![0, 0, 0, 68, 6, 0];
                bitmap.extend([255; 62]);
                bitmap[6] = 127;
                bytes.splice(164..170, bitmap);
                bytes[148..152].copy_from_slice(&495u32.to_be_bytes());
                let n = bytes.len() as u64;
                bytes[8..16].copy_from_slice(&n.to_be_bytes());
            }
            let path = scratch.path().join(format!("bitmap{edition}.grib"));
            std::fs::write(&path, bytes).unwrap();
            let fields = read_native(&path, [-1.0, -1.0, 31.0, 61.0], scratch.path()).unwrap();
            assert_eq!(
                fields[0].values.iter().filter(|v| v.is_none()).count(),
                1,
                "edition {edition}"
            );
            assert_eq!(fields[0].values[0], None);
        }
    }
    #[test]
    fn mixed_grids_keep_their_own_coordinates_and_callback_is_incremental() {
        let scratch = scratch();
        let mut a =
            std::fs::read(root().join("tests/fixtures/ecmwf/regular_ll_sfc_grib1.grib")).unwrap();
        let mut b = a.clone();
        // Shift the GRIB1 grid north by one degree (millidegrees).
        for range in [70..73, 77..80] {
            let n = u32::from_be_bytes([0, b[range.start], b[range.start + 1], b[range.start + 2]])
                + 1000;
            b[range].copy_from_slice(&n.to_be_bytes()[1..]);
        }
        a.extend(b);
        let path = scratch.path().join("mixed.grib");
        std::fs::write(&path, a).unwrap();
        let fields = read_native(&path, [-1.0, -2.0, 31.0, 62.0], scratch.path()).unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields[1].axes[0].values[0],
            fields[0].axes[0].values[0] + 1.0
        );
        let mut count = 0;
        let result = visit_native(&path, [-1.0, -2.0, 31.0, 62.0], scratch.path(), &mut |_| {
            count += 1;
            anyhow::bail!("stop")
        });
        assert!(result.is_err());
        assert_eq!(count, 1);
        assert!(terrio::config::get("GRIB_NORMALIZE_UNITS").is_none());
    }
}

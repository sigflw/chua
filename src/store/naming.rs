use super::{Axis, Dataset};
use crate::dataset_labels;
use anyhow::{Result, ensure};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fs,
    path::Path,
};

const NAME_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b',')
    .remove(b'+');

fn fingerprint(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text))[..16].into()
}

fn compact(text: &str) -> String {
    let mut name = utf8_percent_encode(text, NAME_ESCAPE).to_string();
    if name.len() > 120 {
        name.truncate(103);
        if let Some(escape) = name.rfind('%').filter(|i| name.len() - i < 3) {
            name.truncate(escape);
        }
        name.push('-');
        name.push_str(&fingerprint(text));
    }
    name
}

fn grid_reference(dataset: &Dataset, axes: &[Axis]) -> Result<String> {
    if axes.is_empty() {
        return Ok("scalar".into());
    }
    let axis = |name, unit| axes.iter().find(|a| a.name == name || a.units == unit);
    let xy = axis("longitude", "degrees_east").zip(axis("latitude", "degrees_north"));
    if let Some((x, y)) = xy {
        let spacing = ["longitude_spacing_degrees", "latitude_spacing_degrees"].map(|key| {
            dataset
                .attributes
                .get(key)
                .and_then(|v| v.parse::<f64>().ok())
        });
        let key = fingerprint(serde_json::to_vec(&(x, y, spacing))?);
        Ok(format!("grid-{}x{}-{key}", x.values.len(), y.values.len()))
    } else {
        Ok(format!("grid-{}", fingerprint(serde_json::to_vec(axes)?)))
    }
}

pub(super) fn dataset_stem(
    db: &Connection,
    dataset: &Dataset,
    axes: &[Axis],
) -> Result<(String, Option<String>)> {
    ensure!(
        dataset
            .id
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..")),
        "empty or traversal component in dataset ID"
    );
    let route = dataset_labels::route(&dataset.product);
    let directory = compact(&format!("{}-{route}", dataset.provider));
    let grid = dataset
        .station
        .is_none()
        .then(|| grid_reference(dataset, axes))
        .transpose()?;
    let spatial = dataset
        .station
        .as_ref()
        .map(|s| s.code.as_str())
        .or(grid.as_deref())
        .unwrap();
    let mut parts = vec![dataset.variable.clone(), spatial.into()];
    let pressure = axes
        .iter()
        .find(|axis| axis.units.eq_ignore_ascii_case("hPa"));
    parts.extend(dataset_labels::qualifiers(
        &dataset.product,
        &dataset.attributes,
        pressure.map(|axis| axis.values.as_slice()),
    ));
    let base = format!("data/{directory}/{}", compact(&parts.join("--")));
    let mut query = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM dataset WHERE file_stem=?1)")?;
    for number in 1..u64::MAX {
        let stem = if number == 1 {
            base.clone()
        } else {
            format!("{base}--set-{number}")
        };
        if !query.query_row([&stem], |r| r.get::<_, bool>(0))? {
            return Ok((stem, grid));
        }
    }
    anyhow::bail!("dataset file stems exhausted")
}
fn occupied(parent: &Path) -> Result<HashSet<String>> {
    if !parent.exists() {
        return Ok(HashSet::new());
    }
    Ok(fs::read_dir(parent)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().to_lowercase()))
        .collect::<std::io::Result<_>>()?)
}

#[derive(Default)]
pub(super) struct ArtifactNames(HashMap<String, HashSet<String>>);

impl ArtifactNames {
    pub(super) fn next(
        &mut self,
        root: &Path,
        stem: &str,
        first: &str,
        last: &str,
    ) -> Result<String> {
        ensure!(
            stem.starts_with("data/")
                && stem.split('/').count() == 3
                && stem.split('/').all(|part| !matches!(part, "" | "." | ".."))
                && !stem.contains(['\\', ':', '\0']),
            "invalid dataset artifact stem"
        );
        let (directory, stem) = stem.rsplit_once('/').unwrap();
        const TIME_ESCAPE: &AsciiSet = &NAME_ESCAPE.remove(b'.');
        let label = |s: &str| {
            utf8_percent_encode(&s.replace(':', "").replace(' ', "T"), TIME_ESCAPE).to_string()
        };
        let base = format!("{stem}--{}--{}", label(first), label(last));
        let taken = match self.0.entry(directory.to_string()) {
            Entry::Occupied(existing) => existing.into_mut(),
            Entry::Vacant(new) => {
                for path in [root.join("data"), root.join(directory)] {
                    ensure!(
                        !path.symlink_metadata().is_ok_and(|m| m.is_symlink()),
                        "symlink in artifact directory"
                    );
                }
                new.insert(occupied(&root.join(directory))?)
            }
        };
        for n in 1..u64::MAX {
            let name = if n == 1 {
                format!("{base}.nc")
            } else {
                format!("{base}-{n}.nc")
            };
            ensure!(name.len() <= 255, "artifact filename is too long");
            if taken.insert(name.to_lowercase()) {
                return Ok(format!("{directory}/{name}"));
            }
        }
        anyhow::bail!("artifact filenames exhausted")
    }
}

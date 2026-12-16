use super::{Axis, Dataset};
use crate::dataset_labels;
use anyhow::{Result, ensure};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fs,
    path::{Path, PathBuf},
};

pub(super) enum Layout {
    Legacy(String),
    Flat { stem: String, grid: Option<String> },
}

impl Layout {
    pub(super) fn directory(&self) -> &str {
        match self {
            Self::Legacy(path) => path,
            Self::Flat { stem, .. } => stem.rsplit_once('/').unwrap().0,
        }
    }
}

// Percent escapes are reversible and preserve distinctions between unsafe source
// characters, rather than silently flattening different IDs to the same name.
fn component(value: &str) -> Result<String> {
    let name = escape(value)?;
    ensure!(
        name.len() <= 240,
        "dataset ID component is too long for an artifact directory"
    );
    Ok(name)
}

fn escape(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty() && value != "." && value != "..",
        "empty or traversal component in dataset ID"
    );
    let mut name = String::new();
    for (i, byte) in value.bytes().enumerate() {
        if byte.is_ascii_alphanumeric()
            || b"-_,+".contains(&byte)
            || (byte == b'.' && i + 1 < value.len())
        {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    let stem = name.split('.').next().unwrap().to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        name = format!("%{:02X}{}", name.as_bytes()[0], &name[1..]);
    }
    Ok(name)
}

fn digest_hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn compact(text: &str, max: usize) -> Result<String> {
    let mut name = escape(text)?;
    if name.len() > max {
        let suffix = digest_hex(Sha256::digest(text));
        name.truncate(max - suffix.len() - 1);
        if let Some(escape) = name.rfind('%').filter(|i| name.len() - i < 3) {
            name.truncate(escape);
        }
        name.push('-');
        name.push_str(&suffix);
    }
    Ok(name)
}

fn grid_reference(dataset: &Dataset, axes: &[Axis]) -> String {
    let axis = |name, unit| axes.iter().find(|a| a.name == name || a.units == unit);
    let xy = match (
        axis("longitude", "degrees_east"),
        axis("latitude", "degrees_north"),
    ) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let selected: Vec<_> = xy.map_or_else(|| axes.iter().collect(), |xy| xy.to_vec());
    let mut hash = Sha256::new();
    for a in &selected {
        for text in [&a.name, &a.units] {
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text);
        }
        hash.update((a.values.len() as u64).to_le_bytes());
        for value in &a.values {
            hash.update(value.to_le_bytes());
        }
    }
    for key in ["longitude_spacing_degrees", "latitude_spacing_degrees"] {
        if let Some(value) = dataset
            .attributes
            .get(key)
            .and_then(|value| value.parse::<f64>().ok())
        {
            hash.update(key);
            hash.update(value.to_le_bytes());
        }
    }
    let key = digest_hex(hash.finalize());
    match xy {
        Some([x, y]) => format!("grid-{}x{}-{key}", x.values.len(), y.values.len()),
        None if axes.is_empty() => "scalar".into(),
        None => format!("grid-{key}"),
    }
}

pub(super) fn flat(db: &Connection, dataset: &Dataset, axes: &[Axis]) -> Result<Layout> {
    for part in dataset.id.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != "..",
            "empty or traversal component in dataset ID"
        );
    }
    let (provider, route) = dataset_labels::source(&dataset.provider, &dataset.product);
    let directory = compact(&format!("{provider}-{route}"), 120)?;
    let grid = dataset
        .station
        .is_none()
        .then(|| grid_reference(dataset, axes));
    let spatial = dataset
        .station
        .as_ref()
        .map(|s| s.code.as_str())
        .or(grid.as_deref())
        .unwrap();
    let mut parts = vec![dataset.variable.clone(), spatial.into()];
    parts.extend(dataset_labels::qualifiers(
        &dataset.product,
        &dataset.attributes,
    ));
    if let Some(levels) = axes
        .iter()
        .find(|axis| axis.units.eq_ignore_ascii_case("hPa"))
    {
        let levels = levels
            .values
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        parts.push(format!("{}hPa", levels.join(",")));
    }
    let base = format!("data/{directory}/{}", compact(&parts.join("--"), 120)?);
    let mut query = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM dataset WHERE file_stem=?1)")?;
    for number in 1..u64::MAX {
        let stem = if number == 1 {
            base.clone()
        } else {
            format!("{base}--set-{number}")
        };
        if !query.query_row([&stem], |r| r.get::<_, bool>(0))? {
            return Ok(Layout::Flat { stem, grid });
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

pub(super) fn directory(root: &Path, id: &str, reserved: &[String]) -> Result<String> {
    let components = id.split('/').map(component).collect::<Result<Vec<_>>>()?;
    let mut parent = PathBuf::from("data");
    // Reuse the actual spelling of existing parent directories on all platforms.
    for part in &components[..components.len() - 1] {
        let full = root.join(&parent);
        ensure!(
            !full.symlink_metadata().is_ok_and(|m| m.is_symlink()),
            "symlink in artifact directory"
        );
        for n in 1..u64::MAX {
            let candidate = if n == 1 {
                part.clone()
            } else {
                format!("{part}-{n}")
            };
            let existing = if full.exists() {
                fs::read_dir(&full)?
                    .collect::<std::io::Result<Vec<_>>>()?
                    .into_iter()
                    .find(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&candidate)
                    })
            } else {
                None
            };
            match existing {
                Some(entry) => {
                    let kind = entry.file_type()?;
                    ensure!(!kind.is_symlink(), "symlink in artifact directory");
                    if kind.is_dir() {
                        parent.push(entry.file_name());
                        break;
                    }
                }
                None => {
                    parent.push(candidate);
                    break;
                }
            }
        }
    }
    let taken = occupied(&root.join(&parent))?;
    for n in 1..u64::MAX {
        let base = components.last().unwrap();
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let relative = parent.join(&name).to_string_lossy().replace('\\', "/");
        if !taken.contains(&name.to_lowercase())
            && !reserved.iter().any(|d| d.eq_ignore_ascii_case(&relative))
        {
            return Ok(relative);
        }
    }
    anyhow::bail!("artifact directory names exhausted")
}

#[derive(Default)]
pub(super) struct ArtifactNames(HashMap<String, HashSet<String>>);

impl ArtifactNames {
    pub(super) fn next(
        &mut self,
        root: &Path,
        layout: &Layout,
        first: &str,
        last: &str,
    ) -> Result<String> {
        let directory = layout.directory();
        let label = |s: &str| component(&s.replace(':', "").replace(' ', "T"));
        let bounds = format!("{}--{}", label(first)?, label(last)?);
        let base = match layout {
            Layout::Legacy(_) => bounds,
            Layout::Flat { stem, .. } => format!("{}--{bounds}", stem.rsplit_once('/').unwrap().1),
        };
        let taken = match self.0.entry(directory.to_string()) {
            Entry::Occupied(existing) => existing.into_mut(),
            Entry::Vacant(new) => {
                ensure!(
                    directory.starts_with("data/")
                        && !directory.contains(['\\', ':', '\0'])
                        && directory
                            .split('/')
                            .all(|part| !matches!(part, "" | "." | "..")),
                    "invalid artifact directory"
                );
                let mut path = root.to_path_buf();
                for part in directory.split('/') {
                    path.push(part);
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

//! Provider data organized as a small SQLite index and sliceable NetCDF files.
pub mod ana;
mod export;
mod inspection;
mod migration;
mod naming;
mod netcdf;
mod ordered;
mod registry;
pub use inspection::{ArtifactInfo, IntegrityReport};
pub mod time;
pub use time::{DayLabel, ObservationDay, TimeBasis, Timezone};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

/// Current provider station metadata, shared by its datasets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Station {
    pub provider: String,
    pub code: String,
    pub name: Option<String>,
    pub municipality: Option<String>,
    pub region: Option<String>,
    pub uf: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub elevation_m: Option<f64>,
    pub founded_on: Option<String>,
}
impl Station {
    pub fn new(provider: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            code: code.into(),
            ..Default::default()
        }
    }
    pub(crate) fn merge(&mut self, other: &Self) {
        macro_rules! update {($($field:ident),*)=>{$(if other.$field.is_some(){self.$field=other.$field.clone();})*};}
        update!(
            name,
            municipality,
            region,
            uf,
            latitude,
            longitude,
            elevation_m,
            founded_on
        );
    }
}

/// Structural identity and measurement meaning, supplied by acquisition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dataset {
    pub id: String,
    pub provider: String,
    pub product: String,
    pub station: Option<Station>,
    pub variable: String,
    pub units: String,
    pub statistic: String,
    /// The single authority for interpreting native source labels.
    pub time_basis: TimeBasis,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
}

/// Physical cell spacing retained even when a crop contains a single cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeographicSpacing {
    pub longitude_degrees: f64,
    pub latitude_degrees: f64,
}

impl Dataset {
    pub fn geographic_spacing(&self) -> Result<Option<GeographicSpacing>> {
        let longitude = self.attributes.get("longitude_spacing_degrees");
        let latitude = self.attributes.get("latitude_spacing_degrees");
        let (Some(longitude), Some(latitude)) = (longitude, latitude) else {
            ensure!(
                longitude.is_none() && latitude.is_none(),
                "incomplete geographic spacing"
            );
            return Ok(None);
        };
        let spacing = GeographicSpacing {
            longitude_degrees: longitude.parse()?,
            latitude_degrees: latitude.parse()?,
        };
        ensure!(
            spacing.longitude_degrees.is_finite()
                && spacing.longitude_degrees > 0.0
                && spacing.latitude_degrees.is_finite()
                && spacing.latitude_degrees > 0.0,
            "invalid geographic spacing"
        );
        Ok(Some(spacing))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Axis {
    pub name: String,
    pub units: String,
    pub values: Vec<f64>,
}

/// Row-major data: time first, followed by the declared numeric axes.
/// Source labels are retained verbatim. None is a recorded missing value.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub times: Vec<String>,
    pub axes: Vec<Axis>,
    pub values: Vec<Option<f64>>,
}

impl Block {
    pub fn shape(&self) -> Vec<usize> {
        std::iter::once(self.times.len())
            .chain(self.axes.iter().map(|a| a.values.len()))
            .collect()
    }
    pub fn frame_size(&self) -> usize {
        self.axes.iter().map(|a| a.values.len()).product()
    }
    pub fn validate(&self, basis: &TimeBasis) -> Result<()> {
        basis.validate()?;
        let ticks = self.ticks(basis)?;
        ensure!(
            ticks.windows(2).all(|w| w[0] < w[1]),
            "source times must be distinct and ascending within a dataset"
        );
        let mut names = std::collections::HashSet::new();
        let mut length = self.times.len();
        for axis in &self.axes {
            ensure!(
                valid_name(&axis.name)
                    && ![
                        "time",
                        "sample",
                        "time_label",
                        "label_width",
                        "value",
                        "valid"
                    ]
                    .contains(&axis.name.as_str())
                    && names.insert(&axis.name),
                "invalid or duplicate axis name"
            );
            ensure!(
                axis.values.iter().all(|v| v.is_finite()),
                "axis coordinates must be finite"
            );
            ensure!(
                axis.values.windows(2).all(|w| w[0] < w[1])
                    || axis.values.windows(2).all(|w| w[0] > w[1]),
                "axis coordinates must be strictly ordered"
            );
            length = length
                .checked_mul(axis.values.len())
                .context("block shape overflow")?;
        }
        ensure!(
            length == self.values.len(),
            "values do not match block shape"
        );
        ensure!(
            self.values.iter().flatten().all(|v| v.is_finite()),
            "nonfinite provider value"
        );
        Ok(())
    }
    fn ticks(&self, basis: &TimeBasis) -> Result<Vec<i64>> {
        basis.keys(&self.times)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// Inclusive source-label bounds in this dataset's time basis.
    pub start: Option<String>,
    pub end: Option<String>,
    /// Half-open index ranges on named numeric axes.
    pub axes: BTreeMap<String, Range<usize>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub dataset: Dataset,
    pub samples: usize,
    pub first: String,
    pub last: String,
    pub files: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Filter<'a> {
    pub provider: Option<&'a str>,
    pub product: Option<&'a str>,
    pub station: Option<&'a str>,
    pub variable: Option<&'a str>,
}

/// A collection root; the database is private storage, not the public API.
pub struct Collection {
    root: PathBuf,
    db: Connection,
    legacy: bool,
}

struct Chunk {
    id: i64,
    file: String,
}

#[derive(Default)]
struct PendingWrites {
    installed: Vec<PathBuf>,
    superseded: Vec<PathBuf>,
    directories: std::collections::BTreeSet<PathBuf>,
    names: naming::ArtifactNames,
}

fn create_directories(
    path: &Path,
    directories: &mut std::collections::BTreeSet<PathBuf>,
) -> Result<()> {
    let mut parent = path.to_path_buf();
    while !parent.exists() {
        directories.insert(parent.clone());
        if !parent.pop() {
            break;
        }
        if parent.as_os_str().is_empty() {
            parent = PathBuf::from(".");
        }
        directories.insert(parent.clone());
    }
    fs::create_dir_all(path)?;
    directories.insert(path.to_path_buf());
    Ok(())
}
fn sync_directories(directories: &std::collections::BTreeSet<PathBuf>) -> Result<()> {
    #[cfg(unix)]
    {
        let mut dirs: Vec<_> = directories.iter().collect();
        dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for dir in dirs {
            fs::File::open(dir)?.sync_all()?;
        }
    }
    #[cfg(not(unix))]
    let _ = directories;
    Ok(())
}

impl Collection {
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let mut directories = std::collections::BTreeSet::new();
        create_directories(&root.join("data"), &mut directories)?;
        ensure!(
            !root.join("registry.sqlite").exists(),
            "collection already exists"
        );
        let db = Connection::open(root.join("registry.sqlite"))?;
        fs::File::create(root.join(".write.lock"))?;
        db.execute_batch(include_str!("schema.sql"))?;
        sync_directories(&directories)?;
        Ok(Self {
            root: root.to_path_buf(),
            db,
            legacy: false,
        })
    }
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_mode(root.as_ref(), false)
    }
    pub fn open_writable(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_mode(root.as_ref(), true)
    }
    fn open_mode(root: &Path, writable: bool) -> Result<Self> {
        let flags = if writable {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(root.join("registry.sqlite"), flags)?;
        let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
        ensure!(
            matches!(version, 3 | 4),
            "unsupported collection schema; create a fresh collection and re-import provider files"
        );
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            root: root.to_path_buf(),
            db,
            legacy: version == 3,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn dataset(&self, id: &str) -> Result<Dataset> {
        registry::dataset(&self.db, id)
    }
    pub fn list(&self) -> Result<Vec<Entry>> {
        self.find(&Filter::default())
    }
    pub fn find(&self, filter: &Filter<'_>) -> Result<Vec<Entry>> {
        let mut q=self.db.prepare("SELECT d.id,sum(a.samples),(SELECT first_label FROM artifact WHERE dataset=d.id ORDER BY first LIMIT 1),(SELECT last_label FROM artifact WHERE dataset=d.id ORDER BY last DESC LIMIT 1),count(*) FROM dataset d JOIN artifact a ON a.dataset=d.id WHERE (?1 IS NULL OR d.provider=?1) AND (?2 IS NULL OR d.product=?2) AND (?3 IS NULL OR d.station_code=?3) AND (?4 IS NULL OR d.variable=?4) GROUP BY d.id ORDER BY d.id")?;
        let rows = q.query_map(
            params![
                filter.provider,
                filter.product,
                filter.station,
                filter.variable
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, usize>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, usize>(4)?,
                ))
            },
        )?;
        rows.map(|r| {
            let (id, samples, first, last, files) = r?;
            Ok(Entry {
                dataset: self.dataset(&id)?,
                samples,
                first,
                last,
                files,
            })
        })
        .collect()
    }
    fn chunks(&self, id: &str, start: i64, end: i64) -> Result<Vec<Chunk>> {
        let mut q = self.db.prepare(
            "SELECT id,file FROM artifact WHERE dataset=?1 AND last>=?2 AND first<=?3 ORDER BY first",
        )?;
        Ok(q.query_map(params![id, start, end], |r| {
            Ok(Chunk {
                id: r.get(0)?,
                file: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    }
    /// Append new samples. Repeated source labels replace current values, including missing values.
    /// Only overlapping files are rewritten; this collection retains no historical revisions.
    pub fn append(&mut self, dataset: &Dataset, block: &Block) -> Result<()> {
        self.append_many(std::iter::once((dataset, block)))
            .map(|_| ())
    }

    /// Durably publish a batch in one registry transaction. Incoming samples
    /// have the same ordered replacement semantics as consecutive appends.
    /// Returns the number of installed NetCDF files. On error, previously
    /// committed files and registry entries are preserved.
    pub fn append_many<'a>(
        &mut self,
        blocks: impl IntoIterator<Item = (&'a Dataset, &'a Block)>,
    ) -> Result<usize> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".write.lock"))?;
        lock.lock()?;
        let tx = self.db.unchecked_transaction()?;
        let mut pending = PendingWrites::default();
        let result = (|| -> Result<()> {
            for (dataset, block) in blocks {
                self.append_inner(dataset, block, &mut pending)?;
            }
            sync_directories(&pending.directories)?;
            Ok(())
        })();
        if let Err(error) = result {
            drop(tx);
            for path in pending.installed {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        if let Err(error) = tx.commit() {
            for path in pending.installed {
                let _ = fs::remove_file(path);
            }
            return Err(error.into());
        }
        let written = pending.installed.len();
        for path in pending.superseded {
            let _ = fs::remove_file(path);
        }
        Ok(written)
    }
    fn append_inner(
        &self,
        dataset: &Dataset,
        block: &Block,
        pending: &mut PendingWrites,
    ) -> Result<()> {
        block.validate(&dataset.time_basis)?;
        ensure!(
            !block.times.is_empty() && block.axes.iter().all(|a| !a.values.is_empty()),
            "append needs nonempty time and numeric axes"
        );
        for value in [
            &dataset.id,
            &dataset.provider,
            &dataset.product,
            &dataset.variable,
            &dataset.units,
        ] {
            ensure!(!value.trim().is_empty(), "empty dataset definition field");
        }
        if let Some(station) = &dataset.station {
            ensure!(
                station.provider == dataset.provider && !station.code.is_empty(),
                "station identity differs from dataset provider or has an empty code"
            );
            ensure!(
                [station.latitude, station.longitude, station.elevation_m]
                    .into_iter()
                    .flatten()
                    .all(f64::is_finite),
                "nonfinite station coordinate"
            );
        }
        let existing = registry::layout(&self.db, &dataset.id, self.legacy)?;
        let mut definition = dataset.clone();
        if let Some(incoming) = &mut definition.station
            && let Some(mut known) =
                registry::station(&self.db, &incoming.provider, &incoming.code)?
        {
            known.merge(incoming);
            *incoming = known;
        }
        let layout = if let Some(layout) = existing {
            let mut old = self.dataset(&dataset.id)?;
            let same_station = old.station.as_ref().map(|s| (&s.provider, &s.code))
                == dataset.station.as_ref().map(|s| (&s.provider, &s.code));
            ensure!(
                same_station,
                "dataset station changed; use a distinct dataset ID"
            );
            if let (Some(old_station), Some(incoming)) = (&mut old.station, &dataset.station) {
                old_station.merge(incoming);
                definition.station = Some(old_station.clone());
            }
            let mut attributes = std::mem::take(&mut old.attributes);
            let incoming = std::mem::take(&mut definition.attributes);
            ensure!(
                old == definition,
                "dataset definition changed; use a distinct dataset ID"
            );
            for key in ["interval_start", "interval_seconds", "timestamp_position"] {
                ensure!(
                    attributes.get(key) == incoming.get(key),
                    "dataset time interval changed ({key}); use a distinct dataset ID"
                );
            }
            attributes.extend(incoming);
            definition.attributes = attributes;
            layout
        } else if self.legacy {
            let mut query = self.db.prepare("SELECT directory FROM dataset")?;
            let reserved = query
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            naming::Layout::Legacy(naming::directory(&self.root, &dataset.id, &reserved)?)
        } else {
            naming::flat(&self.db, &definition, &block.axes)?
        };
        let ticks = block.ticks(&dataset.time_basis)?;
        let chunks = self.chunks(&dataset.id, ticks[0], *ticks.last().unwrap())?;
        // Every chunk in one dataset has the same spatial coordinates.
        if let Some(c) = self.chunks(&dataset.id, i64::MIN, i64::MAX)?.first() {
            ensure!(
                netcdf::axes(&self.root.join(&c.file))? == block.axes,
                "dataset axes changed; use a distinct dataset ID"
            );
        }
        let frame = block.frame_size();
        let mut rows = BTreeMap::new();
        for c in &chunks {
            let old = netcdf::read(&self.root.join(&c.file), &Selection::default())?;
            for (i, t) in old.times.iter().enumerate() {
                rows.insert(
                    dataset.time_basis.key(t)?,
                    (t.clone(), old.values[i * frame..(i + 1) * frame].to_vec()),
                );
            }
        }
        for (i, t) in block.times.iter().enumerate() {
            rows.insert(
                ticks[i],
                (t.clone(), block.values[i * frame..(i + 1) * frame].to_vec()),
            );
        }
        // Bound files by roughly one million cells, and at most 65,536 time labels.
        let batch = (1_048_576 / frame).clamp(1, 65_536);
        let rows: Vec<_> = rows.into_values().collect();
        let root = self.root.clone();
        let tx = &self.db;
        registry::write_dataset(tx, &definition, &layout)?;

        for c in &chunks {
            tx.execute("DELETE FROM artifact WHERE id=?1", [c.id])?;
        }
        for part in rows.chunks(batch) {
            let new = Block {
                times: part.iter().map(|r| r.0.clone()).collect(),
                axes: block.axes.clone(),
                values: part.iter().flat_map(|r| r.1.iter().copied()).collect(),
            };
            let file =
                pending
                    .names
                    .next(&root, &layout, &new.times[0], new.times.last().unwrap())?;
            let directory_path = root.join(layout.directory());
            create_directories(&directory_path, &mut pending.directories)?;
            let tmp = tempfile::NamedTempFile::new_in(&directory_path)?;
            netcdf::write(tmp.path(), &definition, &new)?;
            tmp.as_file().sync_all()?;
            let path = root.join(&file);
            tmp.persist_noclobber(&path)?;
            pending.installed.push(path);
            tx.execute("INSERT INTO artifact(dataset,file,first,last,first_label,last_label,samples) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![dataset.id,file,dataset.time_basis.key(&new.times[0])?,dataset.time_basis.key(new.times.last().unwrap())?,new.times[0],new.times.last().unwrap(),new.times.len()])?;
        }
        pending
            .superseded
            .extend(chunks.into_iter().map(|c| root.join(c.file)));
        Ok(())
    }
    /// Read selected files and array windows in time order. Values use native HDF5 slices.
    /// The callback keeps analysis/export memory bounded by a single artifact window.
    pub fn visit(
        &self,
        id: &str,
        selection: &Selection,
        mut f: impl FnMut(Block) -> Result<()>,
    ) -> Result<()> {
        let definition = self.dataset(id)?;
        let start = selection
            .start
            .as_deref()
            .map(|label| definition.time_basis.key(label))
            .transpose()?
            .unwrap_or(i64::MIN);
        let end = selection
            .end
            .as_deref()
            .map(|label| definition.time_basis.key(label))
            .transpose()?
            .unwrap_or(i64::MAX);
        ensure!(start <= end, "selection start is after end");
        // Readers retain the shared lease while a writer replaces overlapping chunks.
        let lock = fs::OpenOptions::new()
            .read(true)
            .open(self.root.join(".write.lock"))?;
        lock.lock_shared()?;
        let mut chunks = self.chunks(id, start, end)?;
        if chunks.is_empty() {
            // Still validate axes and return the selected coordinate metadata.
            chunks = self
                .chunks(id, i64::MIN, i64::MAX)?
                .into_iter()
                .take(1)
                .collect();
        }
        for c in chunks {
            let block = netcdf::read(&self.root.join(c.file), selection)?;
            f(block)?;
        }
        Ok(())
    }
    pub fn read(&self, id: &str, selection: &Selection) -> Result<Block> {
        let mut result = Block {
            times: Vec::new(),
            axes: Vec::new(),
            values: Vec::new(),
        };
        self.visit(id, selection, |b| {
            result.axes = b.axes;
            result.times.extend(b.times);
            result.values.extend(b.values);
            Ok(())
        })?;
        Ok(result)
    }
}

//! Provider data organized as a small SQLite index and sliceable NetCDF files.
mod netcdf;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

/// Structural identity and measurement meaning, supplied by acquisition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dataset {
    pub id: String,
    pub provider: String,
    pub product: String,
    pub station: Option<String>,
    pub variable: String,
    pub units: String,
    pub statistic: String,
    /// The provider's time basis, for example UTC, date_only or source_wall_time.
    pub time_basis: String,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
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
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.times.is_empty(),
            "a block needs at least one time label"
        );
        let ticks = self.ticks()?;
        ensure!(
            ticks.windows(2).all(|w| w[0] < w[1]),
            "source times must be distinct and ascending within a dataset"
        );
        let mut names = std::collections::HashSet::new();
        let mut length = self.times.len();
        for axis in &self.axes {
            ensure!(
                valid_name(&axis.name)
                    && !["time", "time_label", "label_width", "value", "valid"]
                        .contains(&axis.name.as_str())
                    && names.insert(&axis.name),
                "invalid or duplicate axis name"
            );
            ensure!(
                !axis.values.is_empty() && axis.values.iter().all(|v| v.is_finite()),
                "axis coordinates must be nonempty and finite"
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
    fn ticks(&self) -> Result<Vec<i64>> {
        self.times.iter().map(|t| time_key(t)).collect()
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// Encode a source timestamp for indexing, retaining its original label in NetCDF.
/// Explicit offsets identify instants; unzoned labels retain their source wall time.
/// This does not select a destination timezone, resample or round timestamps.
pub fn time_key(label: &str) -> Result<i64> {
    if let Ok(time) = DateTime::parse_from_rfc3339(label)
        .or_else(|_| DateTime::parse_from_str(label, "%Y-%m-%dT%H:%M:%S%.f%z"))
    {
        return time
            .timestamp_nanos_opt()
            .context("source time is outside nanosecond coordinate range (1678–2261)");
    }
    let local = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(label, f).ok())
    .or_else(|| {
        NaiveDate::parse_from_str(label, "%Y-%m-%d")
            .ok()
            .map(|d| d.and_hms_opt(0, 0, 0).unwrap())
    })
    .with_context(|| format!("invalid source time label {label:?}"))?;
    local
        .and_utc()
        .timestamp_nanos_opt()
        .context("source time is outside nanosecond coordinate range (1678–2261)")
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
}

struct Chunk {
    id: i64,
    file: String,
}

impl Collection {
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        fs::create_dir_all(root.join("data"))?;
        ensure!(
            !root.join("registry.sqlite").exists(),
            "collection already exists"
        );
        let db = Connection::open(root.join("registry.sqlite"))?;
        fs::File::create(root.join(".write.lock"))?;
        db.execute_batch("PRAGMA foreign_keys=ON;
            PRAGMA user_version=1;
            CREATE TABLE dataset(id TEXT PRIMARY KEY, definition TEXT NOT NULL);
            CREATE INDEX dataset_lookup ON dataset(json_extract(definition,'$.provider'),json_extract(definition,'$.product'),json_extract(definition,'$.station'),json_extract(definition,'$.variable'));
            CREATE TABLE chunk(id INTEGER PRIMARY KEY AUTOINCREMENT, dataset TEXT NOT NULL REFERENCES dataset(id), file TEXT NOT NULL UNIQUE, first INTEGER NOT NULL, last INTEGER NOT NULL, first_label TEXT NOT NULL, last_label TEXT NOT NULL, samples INTEGER NOT NULL);
            CREATE INDEX chunk_time ON chunk(dataset,first,last);")?;
        Ok(Self {
            root: root.to_path_buf(),
            db,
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
        ensure!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 1,
            "unsupported collection schema"
        );
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            root: root.to_path_buf(),
            db,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn dataset(&self, id: &str) -> Result<Dataset> {
        let json: String = self
            .db
            .query_row("SELECT definition FROM dataset WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .with_context(|| format!("unknown dataset {id:?}"))?;
        Ok(serde_json::from_str(&json)?)
    }
    pub fn list(&self) -> Result<Vec<Entry>> {
        self.find(&Filter::default())
    }
    pub fn find(&self, filter: &Filter<'_>) -> Result<Vec<Entry>> {
        let mut q = self.db.prepare("SELECT d.definition,sum(c.samples),(SELECT first_label FROM chunk WHERE dataset=d.id ORDER BY first LIMIT 1),(SELECT last_label FROM chunk WHERE dataset=d.id ORDER BY last DESC LIMIT 1),count(*) FROM dataset d JOIN chunk c ON c.dataset=d.id
            WHERE (?1 IS NULL OR json_extract(d.definition,'$.provider')=?1) AND (?2 IS NULL OR json_extract(d.definition,'$.product')=?2) AND (?3 IS NULL OR json_extract(d.definition,'$.station')=?3) AND (?4 IS NULL OR json_extract(d.definition,'$.variable')=?4)
            GROUP BY d.id ORDER BY d.id")?;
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
            let (json, samples, first, last, files) = r?;
            Ok(Entry {
                dataset: serde_json::from_str(&json)?,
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
            "SELECT id,file FROM chunk WHERE dataset=?1 AND last>=?2 AND first<=?3 ORDER BY first",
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
        block.validate()?;
        for value in [
            &dataset.id,
            &dataset.provider,
            &dataset.product,
            &dataset.variable,
            &dataset.units,
            &dataset.time_basis,
        ] {
            ensure!(!value.trim().is_empty(), "empty dataset definition field");
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".write.lock"))?;
        lock.lock()?;
        let existing: Option<String> = self
            .db
            .query_row(
                "SELECT definition FROM dataset WHERE id=?1",
                [&dataset.id],
                |r| r.get(0),
            )
            .optional()?;
        let mut definition = dataset.clone();
        if let Some(json) = existing {
            let mut old = serde_json::from_str::<Dataset>(&json)?;
            let mut attributes = std::mem::take(&mut old.attributes);
            let incoming = std::mem::take(&mut definition.attributes);
            ensure!(
                old == definition,
                "dataset definition changed; use a distinct dataset ID"
            );
            attributes.extend(incoming);
            definition.attributes = attributes;
        }
        let ticks = block.ticks()?;
        let chunks = self.chunks(&dataset.id, ticks[0], *ticks.last().unwrap())?;
        // Every chunk in one dataset has the same spatial coordinates.
        if let Some(c) = self.chunks(&dataset.id, i64::MIN, i64::MAX)?.first() {
            ensure!(
                netcdf::axes(&self.root.join("data").join(&c.file))? == block.axes,
                "dataset axes changed; use a distinct dataset ID"
            );
        }
        let frame = block.frame_size();
        let mut rows = BTreeMap::new();
        for c in &chunks {
            let old = netcdf::read(&self.root.join("data").join(&c.file), &Selection::default())?;
            for (i, t) in old.times.iter().enumerate() {
                rows.insert(
                    time_key(t)?,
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
        let tx = self.db.transaction()?;
        tx.execute("INSERT INTO dataset VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET definition=excluded.definition",params![dataset.id,serde_json::to_string(&definition)?])?;
        let mut installed = Vec::new();
        let result = (|| -> Result<()> {
            for c in &chunks {
                tx.execute("DELETE FROM chunk WHERE id=?1", [c.id])?;
            }
            for part in rows.chunks(batch) {
                let new = Block {
                    times: part.iter().map(|r| r.0.clone()).collect(),
                    axes: block.axes.clone(),
                    values: part.iter().flat_map(|r| r.1.iter().copied()).collect(),
                };
                let label: String = format!("{}-{}", dataset.id, new.times[0])
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .take(120)
                    .collect();
                let tmp = tempfile::Builder::new()
                    .prefix(&format!(".stage-{label}-"))
                    .tempfile_in(root.join("data"))?;
                netcdf::write(tmp.path(), &definition, &new)?;
                tmp.as_file().sync_all()?;
                let file = format!(
                    "{}.nc",
                    tmp.path()
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .trim_start_matches(".stage-")
                );
                let path = root.join("data").join(&file);
                tmp.persist_noclobber(&path)?;
                installed.push(path);
                tx.execute("INSERT INTO chunk(dataset,file,first,last,first_label,last_label,samples) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![dataset.id,file,time_key(&new.times[0])?,time_key(new.times.last().unwrap())?,new.times[0],new.times.last().unwrap(),new.times.len()])?;
            }
            #[cfg(unix)]
            fs::File::open(root.join("data"))?.sync_all()?;
            Ok(())
        })();
        if let Err(e) = result {
            for p in installed {
                let _ = fs::remove_file(p);
            }
            return Err(e);
        }
        if let Err(e) = tx.commit() {
            for p in installed {
                let _ = fs::remove_file(p);
            }
            return Err(e.into());
        }
        for c in chunks {
            let _ = fs::remove_file(root.join("data").join(c.file));
        }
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
        self.dataset(id)?;
        let start = selection
            .start
            .as_deref()
            .map(time_key)
            .transpose()?
            .unwrap_or(i64::MIN);
        let end = selection
            .end
            .as_deref()
            .map(time_key)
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
            let block = netcdf::read(&self.root.join("data").join(c.file), selection)?;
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

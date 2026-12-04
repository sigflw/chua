use super::{Collection, Filter, Selection, netcdf};
use anyhow::Result;
use serde::Serialize;
use std::{collections::BTreeSet, fs, path::PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct ArtifactInfo {
    pub dataset: String,
    /// Relative to the collection root.
    pub path: PathBuf,
    pub first: String,
    pub last: String,
    pub samples: usize,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct IntegrityReport {
    pub checked_files: usize,
    pub errors: Vec<String>,
}
impl Collection {
    pub fn files(&self, dataset: Option<&str>) -> Result<Vec<ArtifactInfo>> {
        let mut q=self.db.prepare("SELECT dataset,file,first_label,last_label,samples FROM artifact WHERE (?1 IS NULL OR dataset=?1) ORDER BY dataset,first")?;
        Ok(q.query_map([dataset], |r| {
            Ok(ArtifactInfo {
                dataset: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                first: r.get(2)?,
                last: r.get(3)?,
                samples: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    }
    /// Read-only registry and NetCDF integrity inspection; never removes or fixes files.
    pub fn check(&self) -> Result<IntegrityReport> {
        let lock = fs::File::open(self.root.join(".write.lock"))?;
        lock.lock_shared()?;
        let mut report = IntegrityReport::default();
        let status: String = self
            .db
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if status != "ok" {
            report.errors.push(status);
        }
        if self
            .db
            .prepare("PRAGMA foreign_key_check")?
            .query([])?
            .next()?
            .is_some()
        {
            report.errors.push("registry foreign key violation".into());
        }
        let files = self.files(None)?;
        let indexed: BTreeSet<_> = files.iter().map(|f| self.root.join(&f.path)).collect();
        for entry in self.find(&Filter::default())? {
            let mut last = None;
            let mut axes = None;
            for f in files.iter().filter(|f| f.dataset == entry.dataset.id) {
                let result = (|| -> Result<()> {
                    let actual = netcdf::definition(&self.root.join(&f.path))?;
                    let expected = &entry.dataset;
                    anyhow::ensure!(
                        actual.id == expected.id
                            && actual.provider == expected.provider
                            && actual.product == expected.product
                            && actual.variable == expected.variable
                            && actual.units == expected.units
                            && actual.statistic == expected.statistic
                            && actual.time_basis == expected.time_basis
                            && actual.station.as_ref().map(|s| (&s.provider, &s.code))
                                == expected.station.as_ref().map(|s| (&s.provider, &s.code)),
                        "NetCDF definition disagrees with registry"
                    );
                    let block = netcdf::read(&self.root.join(&f.path), &Selection::default())?;
                    block.validate(&entry.dataset.time_basis)?;
                    anyhow::ensure!(
                        block.times.len() == f.samples
                            && block.times.first() == Some(&f.first)
                            && block.times.last() == Some(&f.last),
                        "artifact bounds/count disagree with registry"
                    );
                    let keys = entry.dataset.time_basis.keys(&block.times)?;
                    anyhow::ensure!(!keys.is_empty(), "indexed artifact has no observations");
                    let (indexed_first, indexed_last): (i64, i64) = self.db.query_row(
                        "SELECT first,last FROM artifact WHERE file=?1",
                        [f.path.to_string_lossy().as_ref()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    anyhow::ensure!(
                        keys[0] == indexed_first && keys.last() == Some(&indexed_last),
                        "artifact numeric bounds disagree with registry"
                    );
                    anyhow::ensure!(
                        last.is_none_or(|old| keys[0] > old),
                        "overlapping or unordered artifacts"
                    );
                    anyhow::ensure!(
                        axes.as_ref().is_none_or(|a| *a == block.axes),
                        "axes differ between artifacts"
                    );
                    last = keys.last().copied();
                    axes = Some(block.axes);
                    Ok(())
                })();
                report.checked_files += 1;
                if let Err(e) = result {
                    report.errors.push(format!("{}: {e:#}", f.path.display()));
                }
            }
        }
        let mut dirs = vec![self.root.join("data")];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    dirs.push(entry.path());
                } else if !indexed.contains(&entry.path()) {
                    report
                        .errors
                        .push(format!("unindexed data file: {}", entry.path().display()));
                }
            }
        }
        Ok(report)
    }
}

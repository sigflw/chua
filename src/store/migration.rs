use super::{Collection, create_directories, naming, netcdf, registry, sync_directories};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, DatabaseName, OpenFlags, params};
use std::{collections::BTreeSet, fs, path::Path};

impl Collection {
    /// Copy a schema-3 collection to a new schema-4 directory. The copy contains
    /// the indexed artifacts and optional ANA database with their original data.
    pub fn migrate_flat(&self, destination: impl AsRef<Path>) -> Result<usize> {
        ensure!(
            self.legacy,
            "only schema-3 collections need layout migration"
        );
        let source = self.root.canonicalize()?;
        let data = source.join("data");
        ensure!(
            data.canonicalize()? == data,
            "symlink in source data directory"
        );
        let destination = destination.as_ref();
        let name = destination
            .file_name()
            .context("destination must name a new directory")?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        ensure!(
            !parent.starts_with(&source),
            "destination must be outside the source collection"
        );
        let destination = parent.join(name);
        ensure!(
            destination
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "destination already exists or is inaccessible: {}",
            destination.display()
        );

        let lock = fs::File::open(source.join(".write.lock"))?;
        lock.lock_shared()?;
        let stage = tempfile::Builder::new()
            .prefix(".chua-migration-")
            .tempdir_in(&parent)?;
        let copy = Collection::create(stage.path())?;
        let mut directories = BTreeSet::new();
        let mut names = naming::ArtifactNames::default();
        let tx = copy.db.unchecked_transaction()?;
        let mut station_keys = self
            .db
            .prepare("SELECT provider,code FROM station ORDER BY provider,code")?;
        let stations = station_keys.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for entry in stations {
            let (provider, code) = entry?;
            let station = registry::station(&self.db, &provider, &code)?
                .context("source station disappeared")?;
            registry::write_station(&tx, &station)?;
        }
        let mut definitions = self.db.prepare("SELECT id FROM dataset ORDER BY id")?;
        let mut artifacts = self.db.prepare("SELECT id,file,first,last,first_label,last_label,samples FROM artifact WHERE dataset=?1 ORDER BY first")?;
        let mut count = 0;
        for id in definitions.query_map([], |r| r.get::<_, String>(0))? {
            let id = id?;
            let dataset = self.dataset(&id)?;
            let mut rows = artifacts.query([&id])?;
            let mut layout = None;
            while let Some(row) = rows.next()? {
                let old: String = row.get(1)?;
                let physical = source
                    .join(&old)
                    .canonicalize()
                    .with_context(|| format!("opening indexed artifact {old}"))?;
                ensure!(
                    old.starts_with("data/")
                        && physical.starts_with(&data)
                        && physical.is_file()
                        && physical.extension().is_some_and(|e| e == "nc"),
                    "invalid source artifact path {old}"
                );
                if layout.is_none() {
                    let new_layout = naming::flat(&tx, &dataset, &netcdf::axes(&physical)?)?;
                    registry::write_dataset(&tx, &dataset, &new_layout)?;
                    create_directories(
                        &stage.path().join(new_layout.directory()),
                        &mut directories,
                    )?;
                    layout = Some(new_layout);
                }
                let first: String = row.get(4)?;
                let last: String = row.get(5)?;
                let file = names.next(stage.path(), layout.as_ref().unwrap(), &first, &last)?;
                let installed = stage.path().join(&file);
                fs::copy(physical, &installed)?;
                fs::File::open(installed)?.sync_all()?;
                tx.execute(
                    "INSERT INTO artifact(id,dataset,file,first,last,first_label,last_label,samples) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![row.get::<_, i64>(0)?, id, file, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, first, last, row.get::<_, i64>(6)?],
                )?;
                count += 1;
            }
            ensure!(layout.is_some(), "dataset {id} has no indexed artifacts");
        }
        sync_directories(&directories)?;
        tx.commit()?;
        drop(copy);

        let ana_name = "ana-inspection.sqlite";
        let ana = source.join(ana_name);
        let has_ana = match ana.symlink_metadata() {
            Ok(meta) => {
                ensure!(meta.is_file(), "invalid ANA inspection database");
                let target = stage.path().join(ana_name);
                Connection::open_with_flags(ana, OpenFlags::SQLITE_OPEN_READ_ONLY)?.backup(
                    DatabaseName::Main,
                    &target,
                    None,
                )?;
                fs::File::open(target)?.sync_all()?;
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        // Reserve the destination without replacing any existing directory.
        // Place the registry last so an interrupted copy cannot open as a collection.
        fs::create_dir(&destination)?;
        let publish = || -> Result<()> {
            for name in ["data", ".write.lock"]
                .into_iter()
                .chain(has_ana.then_some(ana_name))
            {
                fs::rename(stage.path().join(name), destination.join(name))?;
            }
            fs::rename(
                stage.path().join("registry.sqlite"),
                destination.join("registry.sqlite"),
            )?;
            sync_directories(&BTreeSet::from([parent, destination.clone()]))
        };
        if let Err(error) = publish() {
            // Only the directory reserved by this invocation can be removed here.
            let _ = fs::remove_dir_all(&destination);
            return Err(error);
        }
        Ok(count)
    }
}

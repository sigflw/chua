use chua::store::{Axis, Block, Collection, Dataset, Filter, Selection, Station, TimeBasis};
use rusqlite::Connection;
use std::{collections::BTreeMap, path::Path};

fn directory() -> tempfile::TempDir {
    let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    tempfile::tempdir_in(runs).unwrap()
}
fn definition(id: &str) -> Dataset {
    Dataset {
        id: id.into(),
        provider: "ana".into(),
        product: "conventional".into(),
        station: Some(Station::new("ana", "0001")),
        variable: "rain".into(),
        units: "mm".into(),
        statistic: "daily_total".into(),
        time_basis: TimeBasis::calendar_dates(),
        attributes: BTreeMap::from([("consistency".into(), "1".into())]),
    }
}
fn block(time: &str, value: Option<f64>) -> Block {
    Block {
        times: vec![time.into()],
        axes: Vec::new(),
        values: vec![value],
    }
}
fn count(db: &Connection, table: &str) -> usize {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn registry_has_typed_shared_stations_and_granular_dataset_attributes() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut rain = definition("ana/conventional/0001/rain");
    let station = rain.station.as_mut().unwrap();
    station.name = Some("Original".into());
    station.latitude = Some(0.0);
    station.longitude = Some(-47.125);
    station.founded_on = Some("1950-01-01".into());
    c.append(&rain, &block("2025-01-01", Some(0.0))).unwrap();
    let mut flow = definition("ana/conventional/0001/flow");
    flow.variable = "flow".into();
    flow.units = "m3/s".into();
    c.append(&flow, &block("2025-01-01", Some(2.5))).unwrap();
    let artifacts = c.files(Some(&flow.id)).unwrap();
    let file = rust_hdf5::H5File::open(dir.path().join(&artifacts[0].path)).unwrap();
    let embedded: Dataset =
        serde_json::from_str(&file.attr("dataset").unwrap().read_string().unwrap()).unwrap();
    assert_eq!(embedded.station.unwrap().name.as_deref(), Some("Original"));
    rain.station.as_mut().unwrap().name = Some("Updated".into());
    rain.station.as_mut().unwrap().latitude = None;
    c.append(&rain, &block("2025-01-02", Some(1.0))).unwrap();
    let metadata = c.dataset(&flow.id).unwrap().station.unwrap();
    assert_eq!(metadata.name.as_deref(), Some("Updated"));
    assert_eq!(metadata.latitude, Some(0.0));
    assert_eq!(metadata.founded_on.as_deref(), Some("1950-01-01"));
    assert_eq!(
        c.find(&Filter {
            provider: Some("ana"),
            station: Some("0001"),
            variable: Some("rain"),
            ..Default::default()
        })
        .unwrap()
        .len(),
        1
    );
    let db = Connection::open_with_flags(
        dir.path().join("registry.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(count(&db, "station"), 1);
    assert_eq!(count(&db, "dataset"), 2);
    assert_eq!(count(&db, "dataset_attribute"), 2);
    let row: (String, String, String) = db
        .query_row(
            "SELECT code,typeof(latitude),typeof(longitude) FROM station",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("0001".into(), "real".into(), "real".into()));
    assert_eq!(db.query_row("SELECT count(*) FROM pragma_table_info('dataset') WHERE name IN ('definition','attributes')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    assert_eq!(db.query_row("SELECT count(*) FROM dataset_attribute WHERE name IN ('name','latitude','longitude','founded_on')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

#[test]
fn artifact_names_describe_source_bounds_and_collision_numbers_only() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let d = definition("ana/conventional/0001/rain");
    let parent = dir.path().join("data/ana-conventional");
    let normal = parent.join("rain--0001--c1--2025-01-01--2025-01-01.nc");
    let replacement = parent.join("rain--0001--c1--2025-01-01--2025-01-01-2.nc");
    c.append(&d, &block("2025-01-01", Some(1.0))).unwrap();
    assert!(normal.exists());
    c.append(&d, &block("2025-01-01", None)).unwrap();
    assert!(replacement.exists());
    assert!(!normal.exists());
    assert_eq!(c.read(&d.id, &Selection::default()).unwrap().values, [None]);
    c.append(&d, &block("2025-01-01", Some(3.0))).unwrap();
    assert!(normal.exists());
    assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
    let mut case = d.clone();
    case.id = "ANA/conventional/0001/RAIN".into();
    case.variable = "RAIN".into();
    c.append(&case, &block("2025-01-01", Some(7.0))).unwrap();
    assert!(
        parent
            .join("RAIN--0001--c1--set-2--2025-01-01--2025-01-01.nc")
            .exists()
    );
    assert_eq!(
        c.read(&d.id, &Selection::default()).unwrap().values,
        [Some(3.0)]
    );
}

#[test]
fn unregistered_files_are_preserved_and_source_time_precision_is_named() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = definition("ana/conventional/0001/rain");
    d.time_basis = TimeBasis::OffsetTimestamps;
    c.append(&d, &block("2025-01-01T23:59:00.123456789+02:00", Some(1.0)))
        .unwrap();
    let parent = dir.path().join("data/ana-conventional");
    assert!(
        parent
            .join("rain--0001--c1--2025-01-01T235900.123456789+0200--2025-01-01T235900.123456789+0200.nc")
            .exists()
    );
    let occupied = parent.join("RAIN--0001--C1--2025-01-02T000000+0200--2025-01-02T000000+0200.NC");
    std::fs::write(&occupied, b"unrelated file").unwrap();
    c.append(&d, &block("2025-01-02T00:00:00+02:00", Some(2.0)))
        .unwrap();
    assert_eq!(std::fs::read(occupied).unwrap(), b"unrelated file");
    assert!(
        parent
            .join("rain--0001--c1--2025-01-02T000000+0200--2025-01-02T000000+0200-2.nc")
            .exists()
    );
}

#[test]
fn unsafe_dataset_components_are_escaped_or_rejected() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = definition("ana/conventional/0001/rain:raw/CON");
    d.variable = "rain:raw".into();
    c.append(&d, &block("2025-01-01", Some(1.0))).unwrap();
    assert!(
        dir.path()
            .join("data/ana-conventional/rain%3Araw--0001--c1--2025-01-01--2025-01-01.nc")
            .exists()
    );
    for id in ["../outside", "ana/../outside", "/absolute", "ana//empty"] {
        assert!(
            c.append(&definition(id), &block("2025-01-01", Some(1.0)))
                .is_err()
        );
    }
    assert_eq!(c.list().unwrap().len(), 1);
    // Opaque ID components never become intermediate directories.
    let parent = dir.path().join("data/occupied");
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(parent.join("file"), b"unrelated").unwrap();
    c.append(
        &definition("occupied/file/child"),
        &block("2025-01-01", Some(3.0)),
    )
    .unwrap();
    assert_eq!(
        c.files(Some("occupied/file/child")).unwrap()[0]
            .path
            .components()
            .count(),
        3
    );
    assert_eq!(std::fs::read(parent.join("file")).unwrap(), b"unrelated");
}

#[test]
fn old_registry_is_rejected_without_modification() {
    let dir = directory();
    let path = dir.path().join("registry.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA user_version=1;CREATE TABLE dataset(id TEXT PRIMARY KEY,definition TEXT);",
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    for result in [
        Collection::open(dir.path()),
        Collection::open_writable(dir.path()),
    ] {
        let error = result.err().unwrap().to_string();
        assert!(error.contains("fresh collection") && error.contains("re-import"));
    }
    assert_eq!(before, std::fs::read(path).unwrap());
    assert!(!dir.path().join("data").exists());
}

#[test]
fn flat_grid_reference_distinguishes_crops_and_reuses_the_same_geometry() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut dataset = definition("some-provider/one-crop");
    dataset.station = None;
    let mut data = Block {
        times: vec!["2025-01-01".into()],
        axes: vec![
            Axis {
                name: "latitude".into(),
                units: "degrees_north".into(),
                values: vec![4.0, 3.0],
            },
            Axis {
                name: "longitude".into(),
                units: "degrees_east".into(),
                values: vec![5.0, 6.0],
            },
        ],
        values: vec![None; 4],
    };
    c.append(&dataset, &data).unwrap();
    let mut same = dataset.clone();
    same.id = "some-provider/another-variable".into();
    same.variable = "temperature".into();
    c.append(&same, &data).unwrap();
    let mut other = dataset.clone();
    other.id = format!("some-provider/{}", "long-crop-identity".repeat(20));
    other.variable = "long_variable_".repeat(30);
    data.axes[1].values = vec![6.0, 7.0];
    c.append(&other, &data).unwrap();
    let db = Connection::open(dir.path().join("registry.sqlite")).unwrap();
    let reference = |id: &str| {
        db.query_row(
            "SELECT grid_reference FROM dataset WHERE id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    assert!(reference(&dataset.id).starts_with("grid-2x2-"));
    assert_eq!(reference(&dataset.id), reference(&same.id));
    assert_ne!(reference(&dataset.id), reference(&other.id));
    for file in c.files(None).unwrap() {
        assert_eq!(file.path.components().count(), 3);
        assert!(file.path.file_name().unwrap().len() < 255);
    }
}

#[test]
fn schema_three_stays_writable_and_migration_copies_without_changing_source() {
    let run = directory();
    let source = run.path().join("legacy");
    let destination = run.path().join("flat");
    drop(Collection::create(&source).unwrap());
    let db = Connection::open(source.join("registry.sqlite")).unwrap();
    db.execute_batch(
        "ALTER TABLE dataset DROP COLUMN grid_reference;
         ALTER TABLE dataset RENAME COLUMN file_stem TO directory;
         PRAGMA user_version=3;",
    )
    .unwrap();
    drop(db);

    let mut legacy = Collection::open_writable(&source).unwrap();
    let d = definition("ana/conventional/0001/rain");
    let first = block("2025-01-01", Some(3.0));
    legacy.append(&d, &first).unwrap();
    let original = legacy.files(Some(&d.id)).unwrap()[0].path.clone();
    assert_eq!(
        original.to_str().unwrap(),
        "data/ana/conventional/0001/rain/2025-01-01--2025-01-01.nc"
    );
    let original_bytes = std::fs::read(source.join(&original)).unwrap();
    let original_db = std::fs::read(source.join("registry.sqlite")).unwrap();
    assert_eq!(legacy.migrate_flat(&destination).unwrap(), 1);
    let mut flat = Collection::open_writable(&destination).unwrap();
    let migrated = flat.files(Some(&d.id)).unwrap()[0].path.clone();
    assert_eq!(
        migrated.to_str().unwrap(),
        "data/ana-conventional/rain--0001--c1--2025-01-01--2025-01-01.nc"
    );
    assert_eq!(flat.dataset(&d.id).unwrap(), d);
    assert_eq!(flat.read(&d.id, &Selection::default()).unwrap(), first);
    assert_eq!(
        std::fs::read(destination.join(&migrated)).unwrap(),
        original_bytes
    );
    assert_eq!(
        std::fs::read(source.join(&original)).unwrap(),
        original_bytes
    );
    assert_eq!(
        std::fs::read(source.join("registry.sqlite")).unwrap(),
        original_db
    );
    assert!(legacy.migrate_flat(&destination).is_err());
    flat.append(&d, &block("2025-01-01", None)).unwrap();
    assert_eq!(
        flat.read(&d.id, &Selection::default()).unwrap().values,
        [None]
    );
    assert!(flat.check().unwrap().errors.is_empty());

    std::fs::remove_file(source.join(original)).unwrap();
    let incomplete = run.path().join("failed");
    assert!(legacy.migrate_flat(&incomplete).is_err());
    assert!(!incomplete.exists());
}

#[test]
fn csv_export_handles_grid_windows_missing_values_and_empty_results() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = definition("ana/grid/rain");
    d.station = None;
    c.append(
        &d,
        &Block {
            times: vec!["2025-01-01".into()],
            axes: vec![chua::store::Axis {
                name: "x".into(),
                units: "m".into(),
                values: vec![1.0, 2.0],
            }],
            values: vec![Some(0.0), None],
        },
    )
    .unwrap();
    let mut csv = Vec::new();
    c.export_csv(&d.id, &Selection::default(), &mut csv)
        .unwrap();
    assert_eq!(
        String::from_utf8(csv).unwrap(),
        "time,x,value\n2025-01-01,1,0\n2025-01-01,2,\n"
    );
    let mut empty = Vec::new();
    c.export_csv(
        &d.id,
        &Selection {
            start: Some("2026-01-01".into()),
            ..Default::default()
        },
        &mut empty,
    )
    .unwrap();
    assert_eq!(empty, b"time,x,value\n");
}

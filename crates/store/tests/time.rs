use chua_store::{
    Block, Collection, Dataset, DayLabel, ObservationDay, Selection, TimeBasis, Timezone,
};
use std::{collections::BTreeMap, path::Path};

fn directory() -> tempfile::TempDir {
    let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs");
    std::fs::create_dir_all(&runs).unwrap();
    tempfile::tempdir_in(runs).unwrap()
}
fn dataset(id: &str, time_basis: TimeBasis) -> Dataset {
    Dataset {
        id: id.into(),
        provider: "source".into(),
        product: "product".into(),
        station: None,
        variable: "rain".into(),
        units: "mm".into(),
        statistic: "as_published".into(),
        time_basis,
        attributes: BTreeMap::new(),
    }
}
fn block(times: &[&str]) -> Block {
    Block {
        times: times.iter().map(|s| s.to_string()).collect(),
        axes: vec![],
        values: times.iter().map(|_| Some(1.25)).collect(),
    }
}

#[test]
fn native_kind_enforces_one_timezone_authority_and_typed_bounds() {
    let zone: Timezone = "America/Sao_Paulo".parse().unwrap();
    let local = TimeBasis::from_label("2025-01-01T12:30", Some(&zone)).unwrap();
    assert!(TimeBasis::from_label("2025-01-01T12:30", None).is_err());
    assert!(TimeBasis::from_label("2025-01-01T12:30:00Z", Some(&zone)).is_err());
    assert!(TimeBasis::from_label("2025-01-01", Some(&zone)).is_err());
    assert!(local.key("2025-01-01T12:30:00Z").is_err());
    assert!(local.key("2025-01-01").is_err());
    assert!(TimeBasis::OffsetTimestamps.key("2025-01-01T12:30").is_err());
    assert!(TimeBasis::calendar_dates().key("2025-01-01T12:30").is_err());
    assert!(
        block(&["2025-01-01T12:30", "2025-01-01T13:30:00Z"])
            .validate(&local)
            .is_err()
    );
    assert!("not/a/zone".parse::<Timezone>().is_err());
    assert!("-00:00".parse::<Timezone>().is_err());
    assert!(
        TimeBasis::OffsetTimestamps
            .key("2025-01-01T12:00:00-00:00")
            .is_err()
    );
    assert!(Timezone::FixedOffset(86400).validate().is_err());
    assert_eq!(
        TimeBasis::OffsetTimestamps
            .key("2025-01-01T12:00:00+0000")
            .unwrap(),
        TimeBasis::OffsetTimestamps
            .key("2025-01-01T09:00:00-03:00")
            .unwrap()
    );

    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let d = dataset("local", local);
    c.append(&d, &block(&["2025-01-01T12:30"])).unwrap();
    assert!(
        c.read(
            &d.id,
            &Selection {
                start: Some("2025-01-01T15:30:00Z".into()),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(
        c.read(
            &d.id,
            &Selection {
                start: Some("2025-01-01T12:30".into()),
                ..Default::default()
            }
        )
        .unwrap()
        .values,
        [Some(1.25)]
    );
    let mut changed = d;
    changed.time_basis = TimeBasis::LocalDateTime {
        timezone: "-03:00".parse().unwrap(),
    };
    assert!(c.append(&changed, &block(&["2025-01-01T13:30"])).is_err());
}

#[test]
fn registry_and_netcdf_roundtrip_time_declarations_without_fake_utc_coordinates() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let observation_day = ObservationDay {
        timezone: "America/New_York".parse().unwrap(),
        start: "07:00:00".parse().unwrap(),
        label: DayLabel::EndDate,
    };
    for (id, basis, label) in [
        (
            "offset",
            TimeBasis::OffsetTimestamps,
            "2025-01-01T12:30:12.123456789-03:00",
        ),
        (
            "fixed",
            TimeBasis::LocalDateTime {
                timezone: "-03:00".parse().unwrap(),
            },
            "2025-01-01T12:30:12.123456789",
        ),
        (
            "named",
            TimeBasis::LocalDateTime {
                timezone: "America/Sao_Paulo".parse().unwrap(),
            },
            "2025-01-01 12:30:00",
        ),
        ("date", TimeBasis::calendar_dates(), "2025-01-01"),
        (
            "day",
            TimeBasis::CalendarDate {
                observation_day: Some(observation_day),
            },
            "2025-01-01",
        ),
    ] {
        let d = dataset(id, basis);
        assert_eq!(
            serde_json::to_value(&d.time_basis).unwrap()["kind"],
            d.time_basis.kind()
        );
        let b = block(&[label]);
        c.append(&d, &b).unwrap();
        assert_eq!(c.dataset(id).unwrap(), d);
        assert_eq!(c.read(id, &Selection::default()).unwrap(), b);
        let path = std::fs::read_dir(dir.path().join("data").join(id))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let file = rust_hdf5::H5File::open(path).unwrap();
        let embedded: Dataset =
            serde_json::from_str(&file.attr("dataset").unwrap().read_string().unwrap()).unwrap();
        assert_eq!(embedded, d);
        let instant = matches!(d.time_basis, TimeBasis::OffsetTimestamps);
        assert_eq!(file.dataset("time").is_ok(), instant);
        assert_eq!(file.dataset("sample").is_ok(), !instant);
        if instant {
            assert_eq!(
                file.dataset("time")
                    .unwrap()
                    .read_numeric_as::<i64>()
                    .unwrap(),
                [d.time_basis.key(label).unwrap()]
            );
        } else {
            assert_eq!(
                file.dataset("sample")
                    .unwrap()
                    .read_numeric_as::<i64>()
                    .unwrap(),
                [0]
            );
            assert_eq!(
                file.dataset("sample")
                    .unwrap()
                    .attr("units")
                    .unwrap()
                    .read_string()
                    .unwrap(),
                "1"
            );
        }
    }
    let db = rusqlite::Connection::open(dir.path().join("registry.sqlite")).unwrap();
    let row: (String, i32, Option<String>, Option<String>) = db.query_row("SELECT time_kind,utc_offset_seconds,timezone_name,day_start FROM dataset WHERE id='fixed'", [], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(row, ("local_datetime".into(), -10800, None, None));
    let row: (String, String, String) = db
        .query_row(
            "SELECT timezone_name,day_start,day_label FROM dataset WHERE id='day'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            "America/New_York".into(),
            "07:00:00".into(),
            "end_date".into()
        )
    );
    for sql in [
        "UPDATE dataset SET timezone_name='UTC' WHERE id='offset'",
        "UPDATE dataset SET timezone_name='UTC' WHERE id='fixed'",
        "UPDATE dataset SET day_start='00:00:00' WHERE id='date'",
        "UPDATE dataset SET timezone_name=NULL WHERE id='named'",
    ] {
        assert!(db.execute(sql, []).is_err());
    }
}

#[test]
fn version_two_registry_requires_reimport_and_is_left_unchanged() {
    let dir = directory();
    let path = dir.path().join("registry.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA user_version=2;CREATE TABLE dataset(id TEXT PRIMARY KEY,time_basis TEXT);",
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    assert!(
        Collection::open(dir.path())
            .err()
            .unwrap()
            .to_string()
            .contains("re-import")
    );
    assert!(Collection::open_writable(dir.path()).is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn appends_cannot_reinterpret_existing_time_intervals() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = dataset("rate", TimeBasis::OffsetTimestamps);
    let b = block(&["2025-01-01T00:00:00Z"]);
    c.append(&d, &b).unwrap();
    d.attributes
        .insert("interval_seconds".into(), "1800".into());
    d.attributes
        .insert("timestamp_position".into(), "interval_start".into());
    assert!(c.append(&d, &b).is_err());
    d.id = "half-hour-rate".into();
    c.append(&d, &b).unwrap();
    let original = d.clone();
    d.attributes
        .insert("interval_seconds".into(), "3600".into());
    assert!(c.append(&d, &b).is_err());
    d = original.clone();
    d.attributes.remove("timestamp_position");
    assert!(c.append(&d, &b).is_err());
    d = original;
    d.attributes
        .insert("measurement".into(), "Updated description".into());
    c.append(&d, &b).unwrap();
    assert_eq!(c.dataset(&d.id).unwrap(), d);
}

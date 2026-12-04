use chua::store::{Axis, Block, Collection, Dataset, Selection, TimeBasis};
use std::collections::BTreeMap;

fn directory() -> tempfile::TempDir {
    let runs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    tempfile::tempdir_in(runs).unwrap()
}
fn dataset() -> Dataset {
    Dataset {
        id: "provider/product/station/variable".into(),
        provider: "provider".into(),
        product: "product".into(),
        station: Some(chua::store::Station::new("provider", "0001")),
        variable: "temperature".into(),
        units: "degree_C".into(),
        statistic: "reading".into(),
        time_basis: TimeBasis::OffsetTimestamps,
        attributes: BTreeMap::new(),
    }
}
fn block(times: &[&str], values: Vec<Option<f64>>) -> Block {
    Block {
        times: times.iter().map(|s| s.to_string()).collect(),
        axes: Vec::new(),
        values,
    }
}

#[test]
fn appends_replace_current_values_without_history_and_preserve_labels() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let d = dataset();
    c.append(
        &d,
        &block(
            &["2025-01-01T23:59:00.123+02:00", "2025-01-02T00:00:00+02:00"],
            vec![Some(-1.25), Some(0.0)],
        ),
    )
    .unwrap();
    c.append(
        &d,
        &block(
            &["2025-01-02T00:00:00+02:00", "2025-01-03T00:00:00+02:00"],
            vec![None, Some(5.5)],
        ),
    )
    .unwrap();
    let got = c.read(&d.id, &Selection::default()).unwrap();
    assert_eq!(got.times[0], "2025-01-01T23:59:00.123+02:00");
    assert_eq!(got.values, vec![Some(-1.25), None, Some(5.5)]);
    let entry = &c.list().unwrap()[0];
    assert_eq!(entry.samples, 3);
    assert_eq!(
        std::fs::read_dir(dir.path().join("data/provider/product/station/variable"))
            .unwrap()
            .count(),
        entry.files
    );
    drop(c);
    let c = Collection::open(dir.path()).unwrap();
    assert_eq!(c.read(&d.id, &Selection::default()).unwrap(), got);
}

#[test]
fn native_time_and_spatial_slices_have_correct_coordinate_value_alignment() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = dataset();
    d.station = None;
    let block = Block {
        times: vec!["2026-01-01T00:00:00Z".into(), "2026-01-01T01:00:00Z".into()],
        axes: vec![
            Axis {
                name: "latitude".into(),
                units: "degrees_north".into(),
                values: vec![2.0, 1.0],
            },
            Axis {
                name: "longitude".into(),
                units: "degrees_east".into(),
                values: vec![10.0, 11.0, 12.0],
            },
        ],
        values: (0..12)
            .map(|v| if v == 11 { None } else { Some(f64::from(v)) })
            .collect(),
    };
    c.append(&d, &block).unwrap();
    let selection = Selection {
        start: Some(block.times[1].clone()),
        axes: BTreeMap::from([("latitude".into(), 1..2), ("longitude".into(), 1..3)]),
        ..Default::default()
    };
    let got = c.read(&d.id, &selection).unwrap();
    assert_eq!(got.shape(), [1, 1, 2]);
    assert_eq!(got.values, vec![Some(10.0), None]);
    assert_eq!(got.axes[0].values, [1.0]);
    assert_eq!(got.axes[1].values, [11.0, 12.0]);
    assert!(
        c.read(
            &d.id,
            &Selection {
                axes: BTreeMap::from([("unknown".into(), 0..1)]),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        c.read(
            &d.id,
            &Selection {
                axes: BTreeMap::from([("longitude".into(), 0..9)]),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn failed_appends_leave_existing_collection_unchanged() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = dataset();
    d.time_basis = TimeBasis::calendar_dates();
    let valid = block(&["2025-01-01"], vec![Some(2.0)]);
    c.append(&d, &valid).unwrap();
    let mut invalid = valid.clone();
    invalid.values[0] = Some(f64::INFINITY);
    assert!(c.append(&d, &invalid).is_err());
    let mut definition = d.clone();
    definition.units = "mm".into();
    assert!(c.append(&definition, &valid).is_err());
    let mut axes = valid.clone();
    axes.axes = vec![Axis {
        name: "x".into(),
        units: "m".into(),
        values: vec![1.0],
    }];
    assert!(c.append(&d, &axes).is_err());
    assert_eq!(c.read(&d.id, &Selection::default()).unwrap(), valid);
}

#[test]
fn empty_collection_is_readable_and_does_not_create_data_on_open() {
    let dir = directory();
    let c = Collection::create(dir.path()).unwrap();
    assert!(c.list().unwrap().is_empty());
    drop(c);
    let absent = dir.path().join("absent");
    assert!(Collection::open(&absent).is_err());
    assert!(!absent.exists());
}

#[test]
fn offset_instants_are_distinct_and_metadata_is_current() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = dataset();
    c.append(
        &d,
        &block(
            &["2025-01-01T01:00:00+03:00", "2025-01-01T01:00:00+02:00"],
            vec![Some(1.0), Some(2.0)],
        ),
    )
    .unwrap();
    d.station.as_mut().unwrap().name = Some("New station name".into());
    c.append(&d, &block(&["2025-01-01T02:00:00+02:00"], vec![Some(3.0)]))
        .unwrap();
    assert_eq!(
        c.dataset(&d.id).unwrap().station.unwrap().name.as_deref(),
        Some("New station name")
    );
    let filter = chua::store::Filter {
        station: Some("0001"),
        ..Default::default()
    };
    assert_eq!(c.find(&filter).unwrap().len(), 1);
    assert_eq!(
        c.read(&d.id, &Selection::default()).unwrap().values,
        [Some(1.0), Some(2.0), Some(3.0)]
    );
    let slice = Selection {
        start: Some("2025-01-01T01:00:00+02:00".into()),
        end: Some("2025-01-01T01:00:00+02:00".into()),
        ..Default::default()
    };
    assert_eq!(c.read(&d.id, &slice).unwrap().values, [Some(2.0)]);
}

#[test]
fn empty_slices_preserve_selected_coordinates_and_validate_axes() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let mut d = dataset();
    d.time_basis = TimeBasis::calendar_dates();
    let mut b = block(&["2025-01-01"], vec![Some(1.0), Some(2.0)]);
    b.axes = vec![Axis {
        name: "x".into(),
        units: "m".into(),
        values: vec![1.0, 2.0],
    }];
    c.append(&d, &b).unwrap();
    let selection = Selection {
        start: Some("2026-01-01".into()),
        axes: BTreeMap::from([("x".into(), 1..2)]),
        ..Default::default()
    };
    assert_eq!(c.read(&d.id, &selection).unwrap().shape(), [0, 1]);
    assert!(
        c.read(
            &d.id,
            &Selection {
                start: Some("2026-01-01".into()),
                axes: BTreeMap::from([("unknown".into(), 0..1)]),
                ..Default::default()
            }
        )
        .is_err()
    );
    let empty_axis = Selection {
        axes: BTreeMap::from([("x".into(), 0..0)]),
        ..Default::default()
    };
    assert_eq!(c.read(&d.id, &empty_axis).unwrap().shape(), [1, 0]);
}

#[test]
fn append_many_rolls_back_all_changes_and_reuses_full_precision_keys() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let d = dataset();
    let original = block(&["2024-01-01T00:00:00.000Z"], vec![Some(7.)]);
    c.append(&d, &original).unwrap();
    let incoming = block(
        &["2024-01-01T00:00:00.000Z", "2024-01-01T00:00:00.003Z"],
        vec![None, Some(0.)],
    );
    let mut bad = d.clone();
    bad.units = "incompatible".into();
    assert!(c.append_many([(&d, &incoming), (&bad, &incoming)]).is_err());
    assert_eq!(c.read(&d.id, &Default::default()).unwrap(), original);
    assert!(c.check().unwrap().errors.is_empty());
    c.append_many([(&d, &incoming)]).unwrap();
    assert_eq!(c.read(&d.id, &Default::default()).unwrap(), incoming);
    assert_eq!(c.files(Some(&d.id)).unwrap().len(), 1);
    assert!(c.check().unwrap().errors.is_empty());
    let unindexed = dir.path().join("data/leftover.tmp");
    std::fs::write(&unindexed, b"incomplete").unwrap();
    assert!(
        c.check()
            .unwrap()
            .errors
            .iter()
            .any(|s| s.contains("unindexed"))
    );
    assert!(
        unindexed.exists(),
        "read-only inspection must not remove user files"
    );
}

#[test]
fn integrity_check_detects_corrupt_numeric_index_bounds_without_repairing_them() {
    let dir = directory();
    let mut c = Collection::create(dir.path()).unwrap();
    let d = dataset();
    c.append(&d, &block(&["2024-01-01T00:00:00.003Z"], vec![Some(0.)]))
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("registry.sqlite")).unwrap();
    db.execute("UPDATE artifact SET first=first-1", []).unwrap();
    let report = c.check().unwrap();
    assert_eq!(report.checked_files, 1);
    assert!(report.errors.iter().any(|e| e.contains("numeric bounds")));
    assert_eq!(c.check().unwrap().errors, report.errors);
}

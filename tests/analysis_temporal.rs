use chrono::{DateTime, Duration, FixedOffset};
use chua::{
    analysis::{
        NormalizedBlock, TemporalMethod, TemporalOptions, TimeInterval, TimestampPosition,
        normalize_time, visit_normalized,
    },
    store::{Axis, Block, Collection, Dataset, TimeBasis},
};
use std::collections::BTreeMap;
fn at(s: &str) -> DateTime<FixedOffset> {
    s.parse().unwrap()
}
fn dataset(units: &str) -> Dataset {
    Dataset {
        id: "source/precipitation".into(),
        provider: "source".into(),
        product: "test".into(),
        station: None,
        variable: "precipitation".into(),
        units: units.into(),
        statistic: "reading".into(),
        time_basis: TimeBasis::OffsetTimestamps,
        attributes: BTreeMap::new(),
    }
}
fn block(times: &[&str], values: Vec<Option<f64>>) -> Block {
    Block {
        times: times.iter().map(|s| (*s).into()).collect(),
        axes: vec![],
        values,
    }
}
fn options(method: TemporalMethod, hours: i64) -> TemporalOptions {
    TemporalOptions::new(
        TimeInterval {
            start: at("2024-01-01T00:00:00Z"),
            end: at("2024-01-01T00:00:00Z") + Duration::hours(hours),
        },
        method,
    )
}
fn directory() -> tempfile::TempDir {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/temporal-normalization/tests");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}
fn collect(c: &Collection, ids: &[String], o: &TemporalOptions) -> Vec<Option<f64>> {
    let mut values = vec![];
    visit_normalized(c, ids, &Default::default(), o, |b| {
        values.extend(b.values);
        Ok(())
    })
    .unwrap();
    values
}
fn close(actual: &[Option<f64>], expected: &[Option<f64>]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        match (a, e) {
            (Some(a), Some(e)) => assert!((a - e).abs() < 1e-10, "{a} != {e}"),
            (None, None) => {}
            _ => panic!("{a:?} != {e:?}"),
        }
    }
}
#[test]
fn point_bins_keep_available_values_zero_signed_means_and_empty_bins() {
    let d = dataset("mm");
    let b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:30:00Z",
            "2024-01-01T01:00:00Z",
            "2024-01-01T01:15:00Z",
            "2024-01-01T02:00:00Z",
        ],
        vec![Some(99.), Some(-2.), Some(4.), None, Some(0.)],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Sum, 3))
            .unwrap()
            .values,
        &[Some(2.), Some(0.), None],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Mean, 3))
            .unwrap()
            .values,
        &[Some(1.), Some(0.), None],
    );
}
#[test]
fn interval_totals_split_conservatively_and_calendar_time_remains_explicit() {
    let mut d = dataset("mm");
    d.statistic = "total".into();
    d.attributes
        .insert("interval_seconds".into(), "10800".into());
    d.attributes
        .insert("timestamp_position".into(), "interval_end".into());
    let b = block(
        &["2024-01-01T03:00:00Z", "2024-01-01T06:00:00Z"],
        vec![Some(12.), Some(6.)],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Sum, 6))
            .unwrap()
            .values,
        &[Some(4.), Some(4.), Some(4.), Some(2.), Some(2.), Some(2.)],
    );
}
#[test]
fn interval_means_weight_actual_duration_across_related_fragments() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let mut a = dataset("K");
    a.statistic = "mean".into();
    a.attributes.insert("interval_seconds".into(), "900".into());
    a.attributes
        .insert("timestamp_position".into(), "interval_end".into());
    c.append(&a, &block(&["2024-01-01T00:15:00Z"], vec![Some(2.)]))
        .unwrap();
    let mut b = a.clone();
    b.id = "source/precipitation-long".into();
    b.attributes
        .insert("interval_seconds".into(), "2700".into());
    c.append(&b, &block(&["2024-01-01T01:00:00Z"], vec![Some(4.)]))
        .unwrap();
    close(
        &collect(&c, &[a.id, b.id], &options(TemporalMethod::Mean, 1)),
        &[Some(3.5)],
    );
}
#[test]
fn pardig_left_hold_integrates_metres_and_partial_hours() {
    let mut d = dataset("m h**-1");
    d.statistic = "instantaneous".into();
    d.attributes.insert("cadence_seconds".into(), "900".into());
    let b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:15:00Z",
            "2024-01-01T00:30:00Z",
            "2024-01-01T00:45:00Z",
        ],
        vec![Some(0.001), Some(0.002), Some(0.003), Some(0.004)],
    );
    let mut o = options(TemporalMethod::Integrate, 2);
    o.output_units = Some("mm".into());
    close(
        &normalize_time(&d, &b, &o).unwrap().values,
        &[Some(2.5), None],
    );
    let mut partial = b;
    partial.values[2] = None;
    close(
        &normalize_time(&d, &partial, &o).unwrap().values,
        &[Some(1.75), None],
    );
}
#[test]
fn rate_gaps_and_subcadence_samples_do_not_overlap_or_hold_indefinitely() {
    let mut d = dataset("mm/hr");
    d.attributes.insert("cadence_seconds".into(), "900".into());
    let b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:10:00Z",
            "2024-01-01T00:45:00Z",
        ],
        vec![Some(6.), Some(12.), Some(0.)],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Integrate, 2))
            .unwrap()
            .values,
        &[Some(4.), None],
    );
}
#[test]
fn imerg_declared_mean_rate_uses_available_halves_without_fabricating_zeros() {
    let mut d = dataset("mm/hr");
    d.statistic = "mean".into();
    d.attributes
        .insert("interval_seconds".into(), "1800".into());
    d.attributes
        .insert("timestamp_position".into(), "interval_start".into());
    let b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:30:00Z",
            "2024-01-01T01:00:00Z",
        ],
        vec![Some(2.), Some(4.), Some(2.)],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Integrate, 3))
            .unwrap()
            .values,
        &[Some(3.), Some(1.), None],
    );
}
#[test]
fn cumulative_grids_use_predecessors_zero_baselines_and_signed_differences() {
    let mut d = dataset("mm");
    d.statistic = "accumulation".into();
    d.attributes
        .insert("cycle".into(), "2024-01-01T00:00:00Z".into());
    d.attributes
        .insert("interval_start".into(), "2024-01-01T00:00:00Z".into());
    let mut b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T03:00:00Z",
            "2024-01-01T06:00:00Z",
        ],
        vec![Some(0.); 4],
    );
    b.axes = vec![
        Axis {
            name: "latitude".into(),
            units: "degrees_north".into(),
            values: vec![0., 1.],
        },
        Axis {
            name: "longitude".into(),
            units: "degrees_east".into(),
            values: vec![0., 1.],
        },
    ];
    b.values.extend([
        Some(3.),
        Some(6.),
        Some(0.),
        None,
        Some(9.),
        Some(3.),
        Some(0.),
        Some(2.),
    ]);
    let o = options(TemporalMethod::Deaccumulate, 6);
    let got = normalize_time(&d, &b, &o).unwrap();
    close(
        &got.values,
        &[
            Some(1.),
            Some(2.),
            Some(0.),
            None,
            Some(1.),
            Some(2.),
            Some(0.),
            None,
            Some(1.),
            Some(2.),
            Some(0.),
            None,
            Some(2.),
            Some(-1.),
            Some(0.),
            None,
            Some(2.),
            Some(-1.),
            Some(0.),
            None,
            Some(2.),
            Some(-1.),
            Some(0.),
            None,
        ],
    );
    let mut later = o;
    later.window.start += Duration::hours(3);
    close(
        &normalize_time(&d, &b, &later).unwrap().values,
        &got.values[12..],
    );
}
#[test]
fn related_origins_are_ordered_by_native_times_and_overlaps_are_rejected() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let mut a = dataset("mm");
    a.statistic = "accumulation".into();
    a.attributes
        .insert("interval_start".into(), "2024-01-01T00:00:00Z".into());
    a.attributes
        .insert("cycle".into(), "2024-01-01T00:00:00Z".into());
    c.append(&a, &block(&["2024-01-01T03:00:00Z"], vec![Some(3.)]))
        .unwrap();
    let mut b = a.clone();
    b.id = "source/later".into();
    b.attributes
        .insert("interval_start".into(), "2024-01-01T03:00:00Z".into());
    c.append(&b, &block(&["2024-01-01T06:00:00Z"], vec![Some(6.)]))
        .unwrap();
    close(
        &collect(
            &c,
            &[b.id.clone(), a.id.clone()],
            &options(TemporalMethod::Deaccumulate, 6),
        ),
        &[Some(1.), Some(1.), Some(1.), Some(2.), Some(2.), Some(2.)],
    );
    c.append(&a, &block(&["2024-01-01T06:00:00Z"], vec![Some(9.)]))
        .unwrap();
    assert!(
        visit_normalized(
            &c,
            &[a.id, b.id],
            &Default::default(),
            &options(TemporalMethod::Deaccumulate, 6),
            |_| Ok(())
        )
        .unwrap_err()
        .to_string()
        .contains("overlapping")
    );
}
#[test]
fn artifact_partitions_do_not_change_rate_or_cumulative_results() {
    for method in [TemporalMethod::Integrate, TemporalMethod::Deaccumulate] {
        let mut d = dataset(if method == TemporalMethod::Integrate {
            "mm/hr"
        } else {
            "mm"
        });
        d.attributes.insert("cadence_seconds".into(), "900".into());
        if method == TemporalMethod::Deaccumulate {
            d.statistic = "accumulation".into();
            d.attributes
                .insert("interval_start".into(), "2024-01-01T00:00:00Z".into());
        }
        let mut b = Block {
            times: vec![],
            axes: vec![],
            values: vec![],
        };
        for i in 0..97 {
            b.times
                .push((at("2024-01-01T00:00:00Z") + Duration::minutes(i * 15)).to_rfc3339());
            b.values
                .push(if i % 11 == 7 { None } else { Some(i as f64) });
        }
        let o = options(method, 25);
        let expected = normalize_time(&d, &b, &o).unwrap();
        for split in [1, 4, 47] {
            let dir = directory();
            let mut c = Collection::create(dir.path().join("collection")).unwrap();
            for range in [0..split, split..97] {
                c.append(
                    &d,
                    &Block {
                        times: b.times[range.clone()].to_vec(),
                        axes: vec![],
                        values: b.values[range].to_vec(),
                    },
                )
                .unwrap();
            }
            close(
                &collect(&c, std::slice::from_ref(&d.id), &o),
                &expected.values,
            );
        }
    }
}
#[test]
fn explicit_support_and_fixed_steps_work_for_unzoned_station_clocks() {
    let mut d = dataset("mm");
    d.time_basis = TimeBasis::LocalDateTime {
        timezone: "-03:00".parse().unwrap(),
    };
    let b = block(
        &["2023-12-31T21:30:00", "2023-12-31T22:00:00"],
        vec![Some(2.), Some(4.)],
    );
    let mut o = options(TemporalMethod::Sum, 1);
    o.step = Duration::minutes(15);
    o.source_step = Some(Duration::minutes(30));
    o.timestamp_position = Some(TimestampPosition::End);
    o.target_timezone = "America/Sao_Paulo".parse().unwrap();
    let got = normalize_time(&d, &b, &o).unwrap();
    close(&got.values, &[Some(1.), Some(1.), Some(2.), Some(2.)]);
    assert_eq!(
        got.intervals[0].end.to_rfc3339(),
        "2023-12-31T21:15:00-03:00"
    );
}
#[test]
fn dst_and_calendar_totals_use_elapsed_duration_and_offset_bearing_bins() {
    let mut d = dataset("mm");
    d.time_basis = TimeBasis::CalendarDate {
        observation_day: Some(chua::store::ObservationDay {
            timezone: "America/New_York".parse().unwrap(),
            start: "00:00:00".parse().unwrap(),
            label: chua::store::DayLabel::StartDate,
        }),
    };
    let b = block(&["2024-11-03"], vec![Some(25.)]);
    let mut o = TemporalOptions::new(
        TimeInterval {
            start: at("2024-11-03T00:00:00-04:00"),
            end: at("2024-11-04T00:00:00-05:00"),
        },
        TemporalMethod::Sum,
    );
    o.target_timezone = "America/New_York".parse().unwrap();
    let got = normalize_time(&d, &b, &o).unwrap();
    assert_eq!(got.values, vec![Some(1.); 25]);
    assert_eq!(
        got.intervals[0].end.to_rfc3339(),
        "2024-11-03T01:00:00-04:00"
    );
    assert_eq!(
        got.intervals[1].end.to_rfc3339(),
        "2024-11-03T01:00:00-05:00"
    );
}
#[test]
fn invalid_operations_and_units_fail_without_normalizing_angular_or_other_units_implicitly() {
    let d = dataset("K");
    let b = block(&["2024-01-01T01:00:00Z"], vec![Some(-1.)]);
    assert!(normalize_time(&d, &b, &options(TemporalMethod::Integrate, 1)).is_err());
    assert!(normalize_time(&d, &b, &options(TemporalMethod::Deaccumulate, 1)).is_err());
    let mut o = options(TemporalMethod::Mean, 1);
    o.output_units = Some("mm".into());
    assert!(normalize_time(&d, &b, &o).is_err());
    o.output_units = None;
    o.step = Duration::zero();
    assert!(normalize_time(&d, &b, &o).is_err());
}
#[test]
fn retained_forecast_files_deaccumulate_to_conserved_hourly_depths() {
    for (provider, factor) in [("ecmwf", 1000.), ("noaa", 1.)] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/forecast/{provider}.grib2"));
        let parse = if provider == "ecmwf" {
            chua::acquisition::providers::ecmwf::ifs::parse_file
        } else {
            chua::acquisition::providers::noaa::gfs::parse_file
        };
        let batches = parse(&path, [-0.1, -0.1, 0.35, 0.35]).unwrap();
        let dir = directory();
        let mut c = Collection::create(dir.path().join("collection")).unwrap();
        for b in &batches {
            c.append(&b.dataset, &b.block).unwrap();
        }
        let first = at("2026-07-20T00:00:00Z");
        let mut o = TemporalOptions::new(
            TimeInterval {
                start: first,
                end: first + Duration::hours(6),
            },
            TemporalMethod::Deaccumulate,
        );
        o.output_units = Some("mm".into());
        let mut ids: Vec<_> = batches.iter().map(|b| b.dataset.id.clone()).collect();
        ids.sort();
        ids.dedup();
        let got = collect(&c, &ids, &o);
        for cell in 0..4 {
            let total = (0..6).map(|h| got[h * 4 + cell].unwrap()).sum::<f64>();
            let expected = batches.last().unwrap().block.values[cell].unwrap() * factor;
            assert!((total - expected).abs() < 1e-10);
        }
    }
}
#[test]
fn csv_representation_has_interval_bounds_axes_units_and_blank_missing() {
    let b = NormalizedBlock {
        intervals: vec![TimeInterval {
            start: at("2024-01-01T00:00:00Z"),
            end: at("2024-01-01T01:00:00Z"),
        }],
        axes: vec![Axis {
            name: "latitude".into(),
            units: "degrees_north".into(),
            values: vec![0., 1.],
        }],
        units: "mm".into(),
        statistic: "total".into(),
        values: vec![Some(0.), None],
    };
    let mut w = csv::Writer::from_writer(vec![]);
    b.write_csv(&mut w).unwrap();
    let s = String::from_utf8(w.into_inner().unwrap()).unwrap();
    assert!(s.contains("00:00:00+00:00,2024-01-01T01:00:00+00:00,0,0,mm"));
    assert!(s.contains(",1,,mm"));
}

#[test]
fn mixed_point_and_interval_support_cannot_reach_an_emitted_bin() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let d = dataset("mm");
    c.append(&d, &block(&["2024-01-01T02:00:00Z"], vec![Some(1.)]))
        .unwrap();
    let mut interval = d.clone();
    interval.id = "source/interval".into();
    interval
        .attributes
        .insert("interval_seconds".into(), "7200".into());
    interval
        .attributes
        .insert("timestamp_position".into(), "interval_end".into());
    c.append(&interval, &block(&["2024-01-01T02:30:00Z"], vec![Some(4.)]))
        .unwrap();
    assert!(
        visit_normalized(
            &c,
            &[d.id, interval.id],
            &Default::default(),
            &options(TemporalMethod::Sum, 3),
            |_| Ok(())
        )
        .unwrap_err()
        .to_string()
        .contains("cannot mix")
    );
}
#[test]
fn explicit_rate_start_keeps_forward_hold_and_conflicting_support_fails() {
    let mut d = dataset("mm/hr");
    let b = block(
        &["2024-01-01T00:00:00Z", "2024-01-01T00:10:00Z"],
        vec![Some(6.), Some(12.)],
    );
    let mut o = options(TemporalMethod::Integrate, 1);
    o.source_step = Some(Duration::minutes(15));
    o.timestamp_position = Some(TimestampPosition::Start);
    close(&normalize_time(&d, &b, &o).unwrap().values, &[Some(4.)]);
    o.timestamp_position = Some(TimestampPosition::End);
    assert!(normalize_time(&d, &b, &o).is_err());
    d.attributes
        .insert("interval_seconds".into(), "1800".into());
    d.attributes
        .insert("timestamp_position".into(), "interval_start".into());
    o.timestamp_position = Some(TimestampPosition::Start);
    assert!(
        normalize_time(&d, &b, &o)
            .unwrap_err()
            .to_string()
            .contains("source-step conflicts")
    );
}
#[test]
fn supplied_cumulative_baseline_is_used_and_missing_baseline_stays_missing() {
    let mut d = dataset("mm");
    d.statistic = "accumulation".into();
    d.attributes
        .insert("interval_start".into(), "2024-01-01T00:00:00Z".into());
    let mut b = block(
        &[
            "2024-01-01T00:00:00Z",
            "2024-01-01T01:00:00Z",
            "2024-01-01T02:00:00Z",
        ],
        vec![Some(7.), Some(10.), Some(12.)],
    );
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Deaccumulate, 2))
            .unwrap()
            .values,
        &[Some(3.), Some(2.)],
    );
    b.values[0] = None;
    close(
        &normalize_time(&d, &b, &options(TemporalMethod::Deaccumulate, 2))
            .unwrap()
            .values,
        &[None, Some(2.)],
    );
}
#[test]
fn separate_forecast_references_are_not_combined() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let mut a = dataset("K");
    a.attributes
        .insert("reference_time".into(), "2024-01-01T00:00:00Z".into());
    c.append(&a, &block(&["2024-01-01T01:00:00Z"], vec![Some(1.)]))
        .unwrap();
    let mut b = a.clone();
    b.id = "source/other-reference".into();
    b.attributes
        .insert("reference_time".into(), "2023-12-31T12:00:00Z".into());
    c.append(&b, &block(&["2024-01-01T02:00:00Z"], vec![Some(2.)]))
        .unwrap();
    assert!(
        visit_normalized(
            &c,
            &[a.id, b.id],
            &Default::default(),
            &options(TemporalMethod::Mean, 2),
            |_| Ok(())
        )
        .unwrap_err()
        .to_string()
        .contains("scientific metadata")
    );
}
#[test]
fn short_queries_use_nearest_context_without_reading_unrelated_old_artifacts() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let d = dataset("mm");
    for (time, value) in [
        ("2000-01-01T01:00:00Z", 99.),
        ("2023-12-31T23:00:00Z", 3.),
        ("2024-01-01T01:00:00Z", 4.),
        ("2025-01-01T01:00:00Z", 5.),
    ] {
        c.append(&d, &block(&[time], vec![Some(value)])).unwrap();
    }
    let old = c
        .files(Some(&d.id))
        .unwrap()
        .into_iter()
        .find(|f| f.first.starts_with("2000"))
        .unwrap();
    std::fs::write(
        c.root().join(old.path),
        b"unrelated old artifact must not be read",
    )
    .unwrap();
    assert_eq!(
        collect(
            &c,
            std::slice::from_ref(&d.id),
            &options(TemporalMethod::Sum, 1)
        ),
        vec![Some(4.)]
    );
}
#[test]
fn normalized_cli_uses_the_library_and_never_changes_collection_files() {
    let dir = directory();
    let root = dir.path().join("collection");
    let mut c = Collection::create(&root).unwrap();
    let d = dataset("mm");
    c.append(
        &d,
        &block(
            &["2024-01-01T00:30:00Z", "2024-01-01T01:00:00Z"],
            vec![Some(2.), Some(3.)],
        ),
    )
    .unwrap();
    let before = std::fs::read(root.join("registry.sqlite")).unwrap();
    let files = c.files(None).unwrap();
    let payload = std::fs::read(root.join(&files[0].path)).unwrap();
    let base = [
        "normalize",
        "--collection",
        root.to_str().unwrap(),
        "--dataset",
        &d.id,
        "--method",
        "sum",
        "--start",
        "2024-01-01T00:00:00Z",
        "--end",
        "2024-01-01T01:00:00Z",
    ];
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(base)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8(output.stdout).unwrap().contains(",5,mm"));
    let destination = dir.path().join("normalized.csv");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(base)
        .arg("--output")
        .arg(&destination)
        .output()
        .unwrap();
    assert!(output.status.success());
    let saved = std::fs::read(&destination).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(base)
        .arg("--output")
        .arg(&destination)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(std::fs::read(&destination).unwrap(), saved);
    let inside = root.join("must-not-create.csv");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(base)
        .arg("--output")
        .arg(&inside)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!inside.exists());
    let failed = dir.path().join("invalid.csv");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(base)
        .args(["--units", "K"])
        .arg("--output")
        .arg(&failed)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!failed.exists());
    assert_eq!(std::fs::read(root.join("registry.sqlite")).unwrap(), before);
    assert_eq!(std::fs::read(root.join(&files[0].path)).unwrap(), payload);
}
#[test]
fn a_failed_station_unit_leaves_successful_native_data_available_to_normalization() {
    use chua::acquisition::{self, DateRange, Request, Source};
    use serde_json::json;
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let station = |code: u32, readings: Vec<(&str, f64)>| json!({"id":code,"codigoEstacao":code.to_string(),"nome":"fixture","nomeEstado":"RIO GRANDE DO SUL","latitude":-30.,"longitude":-51.,"medicoes":readings.into_iter().map(|(at,v)|json!({"id":{"horEstacao":code,"horDataHora":at},"horChuva":v,"horQChuva":0,"horNivelAdotado":null,"horQNivelAdotado":0,"horVazao":null,"horQVazao":0})).collect::<Vec<_>>()});
    let source = dir.path().join("native.json");
    std::fs::write(
        &source,
        serde_json::to_vec(&vec![
            station(
                1,
                vec![("2024-01-01T00:15:00Z", 2.), ("2024-01-01T00:45:00Z", 3.)],
            ),
            station(
                2,
                vec![("2024-01-01T00:15:00Z", 1.), ("2024-01-01T00:15:00Z", 9.)],
            ),
        ])
        .unwrap(),
    )
    .unwrap();
    let mut request = Request::new(
        Source::AnaTelemetry,
        DateRange::new("2024-01-01".parse().unwrap(), "2024-01-01".parse().unwrap()).unwrap(),
    );
    request.variables = vec!["precipitation".into()];
    let report = acquisition::import_with_options(
        &mut c,
        &request,
        &source,
        &dir.path().join("downloads"),
        &Default::default(),
    )
    .unwrap();
    assert!(report.has_failures());
    let entries = c.list().unwrap();
    assert_eq!(entries.len(), 1);
    close(
        &collect(
            &c,
            &[entries[0].dataset.id.clone()],
            &options(TemporalMethod::Sum, 1),
        ),
        &[Some(5.)],
    );
}

#[test]
fn interleaved_fragments_merge_without_reloading_whole_payloads_per_frame() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let mut ids = Vec::new();
    for (name, offset, value) in [("first", 15, 1.), ("second", 30, 2.)] {
        let mut d = dataset("mm");
        d.id = format!("source/{name}");
        let mut b = Block {
            times: Vec::new(),
            axes: Vec::new(),
            values: Vec::new(),
        };
        for i in 0..6 {
            b.times.push(
                (at("2024-01-01T00:00:00Z") + Duration::minutes(offset + i * 30)).to_rfc3339(),
            );
            b.values.push(Some(value));
        }
        c.append(&d, &b).unwrap();
        ids.push(d.id);
    }
    close(
        &collect(&c, &ids, &options(TemporalMethod::Sum, 3)),
        &[Some(6.), Some(6.), Some(6.)],
    );
}
#[test]
fn normalization_carries_state_across_the_native_65536_label_limit() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let d = dataset("mm");
    let start = at("2024-01-01T00:00:00Z");
    let b = Block {
        times: (0..=66000)
            .map(|i| (start + Duration::minutes(i)).to_rfc3339())
            .collect(),
        axes: vec![],
        values: vec![Some(1.); 66001],
    };
    c.append(&d, &b).unwrap();
    assert_eq!(c.files(Some(&d.id)).unwrap().len(), 2);
    let got = collect(
        &c,
        std::slice::from_ref(&d.id),
        &options(TemporalMethod::Sum, 1101),
    );
    assert_eq!(got[..1100], vec![Some(60.); 1100]);
    assert_eq!(got[1100], None);
}

#[test]
fn mean_rates_use_interval_support_from_source_step_or_declared_cadence() {
    let mut d = dataset("mm/hr");
    d.statistic = "mean".into();
    let b = block(&["2024-01-01T01:00:00Z"], vec![Some(2.)]);
    let mut o = options(TemporalMethod::Integrate, 2);
    assert!(
        normalize_time(&d, &b, &o)
            .unwrap_err()
            .to_string()
            .contains("source interval needs")
    );
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    for cadence in [false, true] {
        if cadence {
            d.id = "source/mean-with-cadence".into();
            d.attributes.insert("cadence_seconds".into(), "3600".into());
            o.source_step = None;
        } else {
            o.source_step = Some(Duration::hours(1));
        }
        c.append(&d, &b).unwrap();
        for position in [
            None,
            Some(TimestampPosition::End),
            Some(TimestampPosition::Start),
        ] {
            o.timestamp_position = position;
            let expected = if position == Some(TimestampPosition::Start) {
                vec![None, Some(2.)]
            } else {
                vec![Some(2.), None]
            };
            close(&normalize_time(&d, &b, &o).unwrap().values, &expected);
            close(&collect(&c, std::slice::from_ref(&d.id), &o), &expected);
        }
    }
}

#[test]
fn shared_interval_boundaries_do_not_depend_on_dataset_argument_order() {
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    let mut start = dataset("mm");
    start.statistic = "total".into();
    start
        .attributes
        .insert("interval_seconds".into(), "3600".into());
    start
        .attributes
        .insert("timestamp_position".into(), "interval_start".into());
    let mut end = start.clone();
    end.id = "source/end-labelled".into();
    end.attributes
        .insert("timestamp_position".into(), "interval_end".into());
    let times = ["2024-01-01T01:00:00Z", "2024-01-01T03:00:00Z"];
    c.append(&start, &block(&times, vec![Some(2.), Some(4.)]))
        .unwrap();
    c.append(&end, &block(&times, vec![Some(3.), Some(5.)]))
        .unwrap();
    for ids in [[start.id.clone(), end.id.clone()], [end.id, start.id]] {
        for method in [TemporalMethod::Sum, TemporalMethod::Mean] {
            close(
                &collect(&c, &ids, &options(method, 4)),
                &[Some(3.), Some(2.), Some(5.), Some(4.)],
            );
        }
    }
}

#[test]
fn point_windows_ignore_distant_predecessors_and_successors() {
    let d = dataset("mm");
    let b = block(
        &["1700-01-01T01:00:00Z", "2024-01-01T01:00:00Z"],
        vec![Some(99.), Some(4.)],
    );
    let dir = directory();
    let mut c = Collection::create(dir.path().join("collection")).unwrap();
    c.append(&d, &b).unwrap();
    for method in [TemporalMethod::Sum, TemporalMethod::Mean] {
        for (start, value) in [("1700-01-01T00:00:00Z", 99.), ("2024-01-01T00:00:00Z", 4.)] {
            let o = TemporalOptions::new(
                TimeInterval {
                    start: at(start),
                    end: at(start) + Duration::hours(2),
                },
                method,
            );
            let expected = [Some(value), None];
            close(&normalize_time(&d, &b, &o).unwrap().values, &expected);
            close(&collect(&c, std::slice::from_ref(&d.id), &o), &expected);
        }
    }
}

#[test]
fn normalized_cli_rejects_axis_names_that_conflict_with_csv_columns() {
    let dir = directory();
    let root = dir.path().join("collection");
    let mut c = Collection::create(&root).unwrap();
    for name in ["time_start", "time_end", "units"] {
        let mut d = dataset("mm");
        d.id = format!("source/{name}");
        let mut b = block(&["2024-01-01T01:00:00Z"], vec![Some(2.), Some(3.)]);
        b.axes = vec![Axis {
            name: name.into(),
            units: "1".into(),
            values: vec![0., 1.],
        }];
        c.append(&d, &b).unwrap();
        let destination = dir.path().join(format!("{name}.csv"));
        for file_output in [false, true] {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_chua"));
            command.args([
                "normalize",
                "--collection",
                root.to_str().unwrap(),
                "--dataset",
                &d.id,
                "--method",
                "sum",
                "--start",
                "2024-01-01T00:00:00Z",
                "--end",
                "2024-01-01T01:00:00Z",
            ]);
            if file_output {
                command.arg("--output").arg(&destination);
            }
            let output = command.output().unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains(name), "{error}");
            assert!(
                error.contains("conflicts with normalized CSV columns"),
                "{error}"
            );
            assert!(!destination.exists());
        }
    }
}

#[test]
fn independent_native_fragments_require_complete_cell_interval_support() {
    use chua::analysis::TemporalNormalizer;
    let mut dataset = dataset("mm/hr");
    dataset
        .attributes
        .insert("interval_seconds".into(), "1800".into());
    dataset
        .attributes
        .insert("timestamp_position".into(), "interval_start".into());
    dataset.statistic = "mean".into();
    let mut options = options(TemporalMethod::Integrate, 1);
    options.output_units = Some("mm".into());
    options.require_complete_intervals = true;
    let first = Block {
        times: vec!["2024-01-01T00:00:00Z".into()],
        values: vec![Some(2.0)],
        axes: vec![],
    };
    let second = Block {
        times: vec!["2024-01-01T00:30:00Z".into()],
        values: vec![None],
        axes: vec![],
    };
    let mut engine = TemporalNormalizer::new(&dataset, &[], &options).unwrap();
    let mut values = vec![];
    engine
        .push(&dataset, &first, |b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    engine
        .push(&dataset, &second, |b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    engine
        .finish(|b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    assert_eq!(values, [None]);
}

#[test]
fn minute_point_bins_keep_repeated_reading_weights_only_when_explicit() {
    use chua::analysis::TemporalNormalizer;
    let dataset = dataset("cm");
    let mut opts = options(TemporalMethod::Mean, 2);
    opts.allow_repeated_points = true;
    opts.truncate_points_to_minute = true;
    let first = block(&["2024-01-01T01:00:45Z"], vec![Some(-1.0)]);
    let second = block(&["2024-01-01T01:00:45Z"], vec![Some(0.0)]);
    let mut engine = TemporalNormalizer::new(&dataset, &[], &opts).unwrap();
    let mut values = vec![];
    engine
        .push(&dataset, &first, |b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    engine
        .push(&dataset, &second, |b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    engine
        .finish(|b| {
            values.extend(b.values);
            Ok(())
        })
        .unwrap();
    assert_eq!(values, [Some(-0.5), None]);
    opts.allow_repeated_points = false;
    let mut engine = TemporalNormalizer::new(&dataset, &[], &opts).unwrap();
    engine.push(&dataset, &first, |_| Ok(())).unwrap();
    assert!(engine.push(&dataset, &second, |_| Ok(())).is_err());
}

use chrono::{DateTime, Duration, FixedOffset};
use chua::analysis::{AlignedTime, AlignmentOptions, TimeSelection, align_time};
use chua::store::{Axis, Block, Dataset, DayLabel, ObservationDay, TimeBasis, Timezone};
use std::collections::BTreeMap;

fn dataset(time_basis: TimeBasis) -> Dataset {
    Dataset {
        id: "source/product/variable".into(),
        provider: "source".into(),
        product: "product".into(),
        station: None,
        variable: "precipitation".into(),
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
fn at(s: &str) -> DateTime<FixedOffset> {
    s.parse().unwrap()
}
fn instant(time: &AlignedTime) -> DateTime<FixedOffset> {
    match time {
        AlignedTime::Instant { at, .. } => *at,
        _ => panic!("expected instant"),
    }
}
fn day(zone: &str, boundary: &str, label: DayLabel) -> ObservationDay {
    ObservationDay {
        timezone: zone.parse().unwrap(),
        start: boundary.parse().unwrap(),
        label,
    }
}

#[test]
fn embedded_fixed_and_named_zones_align_to_the_same_instant_and_keep_precision() {
    let options = AlignmentOptions::new("Asia/Kolkata".parse().unwrap());
    for (label, basis) in [
        (
            "2024-07-01T12:15:12.123456789-04:00",
            TimeBasis::OffsetTimestamps,
        ),
        (
            "2024-07-01T12:15:12.123456789",
            TimeBasis::LocalDateTime {
                timezone: "-04:00".parse().unwrap(),
            },
        ),
        (
            "2024-07-01T12:15:12.123456789",
            TimeBasis::LocalDateTime {
                timezone: "America/New_York".parse().unwrap(),
            },
        ),
    ] {
        let source = dataset(basis);
        let b = block(&[label]);
        let aligned = align_time(&source, &b, &options).unwrap();
        assert_eq!(
            instant(&aligned.times[0]).to_rfc3339(),
            "2024-07-01T21:45:12.123456789+05:30"
        );
        assert_eq!(aligned.source_times, b.times);
        assert_eq!(aligned.values, b.values);
        assert_eq!(aligned.source, source);
    }
}

#[test]
fn named_source_zone_uses_historical_rules_and_rejects_dst_gaps_and_folds() {
    let source = dataset(TimeBasis::LocalDateTime {
        timezone: "America/Sao_Paulo".parse().unwrap(),
    });
    let options = AlignmentOptions::new(Timezone::utc());
    let aligned = align_time(
        &source,
        &block(&["2018-01-15T12:00", "2025-01-15T12:00"]),
        &options,
    )
    .unwrap();
    assert_eq!(instant(&aligned.times[0]), at("2018-01-15T14:00:00Z"));
    assert_eq!(instant(&aligned.times[1]), at("2025-01-15T15:00:00Z"));
    let source = dataset(TimeBasis::LocalDateTime {
        timezone: "America/New_York".parse().unwrap(),
    });
    for (label, message) in [
        ("2024-03-10T02:30", "nonexistent"),
        ("2024-11-03T01:30", "ambiguous"),
    ] {
        let error = align_time(&source, &block(&[label]), &options).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    // Offsets distinguish repeated wall-clock times without a second zone declaration.
    let aligned = align_time(
        &dataset(TimeBasis::OffsetTimestamps),
        &block(&["2024-11-03T01:30:00-04:00", "2024-11-03T01:30:00-05:00"]),
        &options,
    )
    .unwrap();
    assert_eq!(
        instant(&aligned.times[1]) - instant(&aligned.times[0]),
        Duration::hours(1)
    );
}

#[test]
fn target_named_zone_changes_offset_at_dst_transition() {
    let source = dataset(TimeBasis::OffsetTimestamps);
    let aligned = align_time(
        &source,
        &block(&["2024-11-03T05:30:00Z", "2024-11-03T06:30:00Z"]),
        &AlignmentOptions::new("America/New_York".parse().unwrap()),
    )
    .unwrap();
    assert_eq!(
        instant(&aligned.times[0]).to_rfc3339(),
        "2024-11-03T01:30:00-04:00"
    );
    assert_eq!(
        instant(&aligned.times[1]).to_rfc3339(),
        "2024-11-03T01:30:00-05:00"
    );
}

#[test]
fn dates_require_a_complete_day_and_boundaries_follow_calendar_dst_rules() {
    let mut source = dataset(TimeBasis::calendar_dates());
    let b = block(&["2024-03-10", "2024-11-03"]);
    let mut options = AlignmentOptions::new(Timezone::utc());
    assert!(
        align_time(&source, &b, &options)
            .unwrap_err()
            .to_string()
            .contains("observation-day")
    );
    options.observation_day = Some(day("America/New_York", "00:00:00", DayLabel::StartDate));
    let aligned = align_time(&source, &b, &options).unwrap();
    for (time, hours) in aligned.times.iter().zip([23, 25]) {
        let AlignedTime::CalendarDay { interval } = time else {
            panic!("date must stay an interval")
        };
        assert_eq!(interval.end - interval.start, Duration::hours(hours));
    }
    source.time_basis = TimeBasis::CalendarDate {
        observation_day: options.observation_day.clone(),
    };
    assert!(align_time(&source, &b, &options).is_err());
    options.observation_day = None;
    assert_eq!(
        align_time(&source, &b, &options).unwrap().times,
        aligned.times
    );

    for (date, label) in [
        ("2025-01-01", DayLabel::StartDate),
        ("2025-01-02", DayLabel::EndDate),
    ] {
        options.observation_day = Some(day("-03:00", "07:00:00", label));
        let aligned = align_time(
            &dataset(TimeBasis::calendar_dates()),
            &block(&[date]),
            &options,
        )
        .unwrap();
        assert_eq!(
            aligned.times,
            [AlignedTime::CalendarDay {
                interval: chua::analysis::TimeInterval {
                    start: at("2025-01-01T10:00:00Z"),
                    end: at("2025-01-02T10:00:00Z")
                }
            }]
        );
    }
    options.observation_day = Some(day("America/New_York", "02:30:00", DayLabel::StartDate));
    assert!(
        align_time(
            &dataset(TimeBasis::calendar_dates()),
            &block(&["2024-03-10"]),
            &options
        )
        .unwrap_err()
        .to_string()
        .contains("nonexistent")
    );
}

#[test]
fn aware_selection_keeps_grid_frames_missing_values_and_native_labels() {
    let source = dataset(TimeBasis::LocalDateTime {
        timezone: "-03:00".parse().unwrap(),
    });
    let mut b = block(&["2025-01-01T12:15:12.125", "2025-01-01T12:45:12.125"]);
    b.axes = vec![Axis {
        name: "latitude".into(),
        units: "degrees_north".into(),
        values: vec![1.0, 0.0],
    }];
    b.values = vec![Some(-1.25), Some(0.0), None, Some(2.5)];
    let mut options = AlignmentOptions::new(Timezone::utc());
    options.selection = TimeSelection {
        start: Some(at("2025-01-01T17:45:12.125+02:00")),
        end: Some(at("2025-01-01T15:45:12.125Z")),
    };
    let aligned = align_time(&source, &b, &options).unwrap();
    assert_eq!(aligned.source_times, [b.times[1].clone()]);
    assert_eq!(aligned.values, [None, Some(2.5)]);
    assert_eq!(aligned.axes, b.axes);
    options.selection.start = Some(at("2026-01-01T00:00:00Z"));
    options.selection.end = None;
    assert!(align_time(&source, &b, &options).unwrap().times.is_empty());
    options.selection.end = Some(at("2025-01-01T00:00:00Z"));
    assert!(align_time(&source, &b, &options).is_err());
}

#[test]
fn native_intervals_and_calendar_days_select_by_overlap_without_resampling() {
    let mut options = AlignmentOptions::new("-03:00".parse().unwrap());
    options.selection = TimeSelection {
        start: Some(at("2025-01-01T00:10:00Z")),
        end: Some(at("2025-01-01T00:20:00Z")),
    };
    let mut source = dataset(TimeBasis::OffsetTimestamps);
    source.attributes = BTreeMap::from([
        ("interval_seconds".into(), "1800".into()),
        ("timestamp_position".into(), "interval_start".into()),
    ]);
    let b = block(&["2025-01-01T00:00:00Z", "2025-01-01T00:30:00Z"]);
    let aligned = align_time(&source, &b, &options).unwrap();
    let AlignedTime::Instant {
        at: time,
        interval: Some(bounds),
    } = &aligned.times[0]
    else {
        panic!("missing source interval")
    };
    assert_eq!(time.to_rfc3339(), "2024-12-31T21:00:00-03:00");
    assert_eq!(bounds.end - bounds.start, Duration::minutes(30));
    assert_eq!(aligned.values, [Some(1.25)]);
    options.selection.start = Some(at("2025-01-01T00:30:00Z"));
    options.selection.end = options.selection.start;
    assert_eq!(
        align_time(&source, &b, &options).unwrap().source_times,
        [b.times[1].clone()]
    );

    source.attributes = BTreeMap::from([("interval_start".into(), "2025-01-01T00:00:00Z".into())]);
    let b = block(&["2025-01-01T01:00:00Z", "2025-01-01T02:00:00Z"]);
    let aligned = align_time(&source, &b, &options).unwrap();
    for (time, hours) in aligned.times.iter().zip([1, 2]) {
        let AlignedTime::Instant {
            interval: Some(bounds),
            ..
        } = time
        else {
            panic!("missing accumulation interval")
        };
        assert_eq!(bounds.end - bounds.start, Duration::hours(hours));
    }
    options.observation_day = Some(day("UTC", "00:00:00", DayLabel::StartDate));
    let dates = align_time(
        &dataset(TimeBasis::calendar_dates()),
        &block(&["2025-01-01"]),
        &options,
    )
    .unwrap();
    assert_eq!(dates.times.len(), 1);
}

#[test]
fn invalid_or_conflicting_alignment_metadata_fails_even_for_empty_blocks() {
    let source = dataset(TimeBasis::OffsetTimestamps);
    let mut options = AlignmentOptions::new(Timezone::FixedOffset(86400));
    assert!(align_time(&source, &block(&[]), &options).is_err());
    options.target_timezone = Timezone::utc();
    options.observation_day = Some(day("UTC", "00:00:00", DayLabel::StartDate));
    assert!(align_time(&source, &block(&[]), &options).is_err());
    options.observation_day = None;
    let mut source = source;
    source
        .attributes
        .insert("interval_seconds".into(), "1800".into());
    assert!(align_time(&source, &block(&["2025-01-01T00:00:00Z"]), &options).is_err());
    source
        .attributes
        .insert("interval_start".into(), "2025-01-01T00:00:00Z".into());
    assert!(align_time(&source, &block(&[]), &options).is_err());
}

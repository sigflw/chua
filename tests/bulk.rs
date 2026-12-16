use chua::{
    acquisition::{self, AcquisitionOptions, DateRange, ErrorPolicy, Request, Source},
    store::{Collection, Filter, Selection},
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
fn directory() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs/lib-improvements/tests");
    fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}
fn request(source: Source) -> Request {
    Request::new(
        source,
        DateRange::new("2024-01-01".parse().unwrap(), "2024-03-01".parse().unwrap()).unwrap(),
    )
}
fn station(code: &str, rows: &[(&str, Option<f64>)]) -> Value {
    json!({"id":code.parse::<u64>().unwrap(),"codigoEstacao":code,"nome":"native fixture","nomeEstado":"RIO GRANDE DO SUL","latitude":-30.,"longitude":-51.,"medicoes":rows.iter().map(|(time,value)|json!({"id":{"horEstacao":code.parse::<u64>().unwrap(),"horDataHora":time},"horChuva":value,"horQChuva":0,"horNivelAdotado":value,"horQNivelAdotado":0,"horVazao":value,"horQVazao":0})).collect::<Vec<_>>()})
}
#[test]
fn bulk_preserves_millisecond_records_nulls_zeroes_and_native_state_metadata() {
    let dir = directory();
    let file = dir.path().join("native.json");
    let rows = [
        ("2024-01-01T00:00:00.000+0000", Some(0.)),
        ("2024-01-01T00:00:00.003+0000", Some(1.)),
        ("2024-01-01T00:00:00.073+0000", None),
        ("2024-01-01T01:00:00.000+0000", Some(2.)),
    ];
    let mut native = station("001", &rows);
    for measurement in native["medicoes"].as_array_mut().unwrap() {
        measurement["horVazao"] = Value::Null;
    }
    fs::write(&file, serde_json::to_vec(&vec![native]).unwrap()).unwrap();
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let mut r = request(Source::AnaTelemetry);
    r.variables = vec!["water_level".into(), "discharge".into()];
    let mut options = AcquisitionOptions::default();
    options.filter.states = vec!["rs".into()];
    options.filter.max_cadence_seconds = Some(3600);
    let report =
        acquisition::import_with_options(&mut c, &r, &file, &dir.path().join("inputs"), &options)
            .unwrap();
    assert!(report.issues.is_empty());
    assert_eq!(report.samples, 8);
    assert_eq!(report.files_written, 2);
    let b = c
        .read("ana/telemetry-json/001/water_level", &Selection::default())
        .unwrap();
    assert_eq!(b.times, rows.iter().map(|r| r.0).collect::<Vec<_>>());
    assert_eq!(b.values, rows.iter().map(|r| r.1).collect::<Vec<_>>());
    assert_eq!(
        c.read("ana/telemetry-json/001/discharge", &Selection::default())
            .unwrap()
            .values,
        vec![None; 4]
    );
    let coverage = chua::analysis::coverage(&c, &Filter::default()).unwrap();
    let level = coverage
        .iter()
        .find(|c| c.variable == "water_level")
        .unwrap();
    assert_eq!(level.zeros, 1);
    assert_eq!(level.missing_values, 1);
    assert!(c.check().unwrap().errors.is_empty());
}
#[test]
fn bad_station_unit_is_rejected_without_losing_good_or_preexisting_results() {
    let dir = directory();
    let file = dir.path().join("native.json");
    let t = "2024-01-01T00:00:00.000+0000";
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let mut r = request(Source::AnaTelemetry);
    r.variables = vec!["water_level".into()];
    fs::write(
        &file,
        serde_json::to_vec(&vec![station("2", &[(t, Some(7.))])]).unwrap(),
    )
    .unwrap();
    acquisition::import_with_options(&mut c, &r, &file, dir.path(), &Default::default()).unwrap();
    fs::write(
        &file,
        serde_json::to_vec(&vec![
            station("1", &[(t, Some(0.))]),
            station("2", &[(t, Some(1.)), (t, Some(9.))]),
        ])
        .unwrap(),
    )
    .unwrap();
    let result =
        acquisition::import_with_options(&mut c, &r, &file, dir.path(), &Default::default())
            .unwrap();
    assert_eq!(
        result
            .issues
            .iter()
            .filter(|i| i.outcome == acquisition::AcquisitionOutcome::Failed)
            .count(),
        1
    );
    assert_eq!(
        c.read("ana/telemetry-json/2/water_level", &Default::default())
            .unwrap()
            .values,
        [Some(7.)]
    );
    assert_eq!(
        c.read("ana/telemetry-json/1/water_level", &Default::default())
            .unwrap()
            .values,
        [Some(0.)]
    );
    assert!(
        acquisition::import_with_options(
            &mut c,
            &r,
            &file,
            dir.path(),
            &AcquisitionOptions {
                on_error: ErrorPolicy::Stop,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(c.check().unwrap().errors.is_empty());
}
#[test]
fn cadence_selection_does_not_mistake_subsecond_daily_clusters_for_hourly_data() {
    let dir = directory();
    let file = dir.path().join("native.json");
    fs::write(
        &file,
        serde_json::to_vec(&vec![station(
            "1",
            &[
                ("2024-01-01T00:00:00.000+0000", Some(0.)),
                ("2024-01-01T00:00:00.003+0000", Some(1.)),
                ("2024-01-02T00:00:00.000+0000", Some(2.)),
            ],
        )])
        .unwrap(),
    )
    .unwrap();
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let r = request(Source::AnaTelemetry);
    let mut options = AcquisitionOptions::default();
    options.filter.max_cadence_seconds = Some(3600);
    let report = acquisition::import_with_options(&mut c, &r, &file, dir.path(), &options).unwrap();
    assert!(c.list().unwrap().is_empty());
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.outcome == acquisition::AcquisitionOutcome::Excluded)
    );
}
#[test]
fn inmet_filters_use_published_metadata_and_reject_unsupported_options() {
    let dir = directory();
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inmet-2025-a001.csv");
    let mut r = Request::new(
        Source::InmetAutomatic,
        DateRange::new("2025-01-01".parse().unwrap(), "2025-01-01".parse().unwrap()).unwrap(),
    );
    r.variables = vec![
        "precipitation".into(),
        "temperature_air".into(),
        "wind_speed".into(),
        "wind_direction".into(),
    ];
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let mut options = AcquisitionOptions::default();
    options.filter.states = vec!["DISTRITO FEDERAL".into()];
    options.filter.max_cadence_seconds = Some(3600);
    let report =
        acquisition::import_with_options(&mut c, &r, &fixture, dir.path(), &options).unwrap();
    assert_eq!(report.samples, 8);
    assert_eq!(c.list().unwrap().len(), 4);
    options.filter.states = vec!["RS".into()];
    let mut empty = Collection::create(dir.path().join("empty")).unwrap();
    acquisition::import_with_options(&mut empty, &r, &fixture, dir.path(), &options).unwrap();
    assert!(empty.list().unwrap().is_empty());
    options.filter.networks = vec!["Telemetria".into()];
    assert!(
        acquisition::import_with_options(&mut empty, &r, &fixture, dir.path(), &options).is_err()
    );
    assert_eq!(
        "ana-hidroweb".parse::<Source>().unwrap(),
        Source::AnaTelemetry
    );
}
#[test]
fn uniplu_conflict_across_parser_batches_does_not_publish_a_partial_gauge() {
    use arrow_array::{Array, Float64Array, RecordBatch, StringArray, TimestampNanosecondArray};
    use parquet::arrow::ArrowWriter;
    let dir = directory();
    let native = dir.path().join("tables");
    fs::create_dir_all(&native).unwrap();
    let strings = |v: Vec<&str>| Arc::new(StringArray::from(v)) as Arc<dyn Array>;
    let doubles = |v: Vec<f64>| Arc::new(Float64Array::from(v)) as Arc<dyn Array>;
    let info = RecordBatch::try_from_iter(vec![
        ("gauge_code", strings(vec!["100", "200"])),
        ("city", strings(vec!["A", "B"])),
        ("state", strings(vec!["RS", "SC"])),
        ("lat", doubles(vec![-30., -28.])),
        ("long", doubles(vec![-51., -50.])),
        ("time_step", strings(vec!["60", "60"])),
        ("elevation", doubles(vec![0., 1.])),
        ("UTC", doubles(vec![-3., -3.])),
        ("network", strings(vec!["Telemetria", "Telemetria"])),
        ("responsible", strings(vec!["ANA", "ANA"])),
    ])
    .unwrap();
    let mut writer = ArrowWriter::try_new(
        fs::File::create(native.join("table_info.parquet")).unwrap(),
        info.schema(),
        None,
    )
    .unwrap();
    writer.write(&info).unwrap();
    writer.close().unwrap();
    let base = chrono::NaiveDate::from_ymd_opt(2024, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_nanos_opt()
        .unwrap();
    let mut codes = vec!["100"; 4097];
    codes.extend(["200", "200"]);
    let mut times = (0..4096)
        .map(|i| base + i * 900_000_000_000i64)
        .collect::<Vec<_>>();
    times.extend([base, base, base + 3_600_000_000_000]);
    let mut rain = vec![0.; 4099];
    rain[4096] = 99.;
    rain[4098] = 1.;
    let data = RecordBatch::try_from_iter(vec![
        ("gauge_code", strings(codes)),
        (
            "datetime",
            Arc::new(TimestampNanosecondArray::from(times)) as Arc<dyn Array>,
        ),
        ("rain_mm", doubles(rain)),
    ])
    .unwrap();
    let mut writer = ArrowWriter::try_new(
        fs::File::create(native.join("table_data.parquet")).unwrap(),
        data.schema(),
        None,
    )
    .unwrap();
    writer.write(&data).unwrap();
    writer.close().unwrap();
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let mut options = AcquisitionOptions::default();
    options.filter.states = vec!["RS".into(), "SC".into()];
    options.filter.networks = vec!["Telemetria".into()];
    options.filter.max_cadence_seconds = Some(3600);
    let report = acquisition::import_with_options(
        &mut c,
        &request(Source::UnipluBr),
        &native,
        dir.path(),
        &options,
    )
    .unwrap();
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.station.as_deref() == Some("100")
                && i.outcome == acquisition::AcquisitionOutcome::Failed)
    );
    assert_eq!(c.list().unwrap().len(), 1);
    assert_eq!(
        c.list().unwrap()[0].dataset.station.as_ref().unwrap().code,
        "200"
    );
    assert_eq!(
        c.read(&c.list().unwrap()[0].dataset.id, &Default::default())
            .unwrap()
            .values,
        [Some(0.), Some(1.)]
    );
    assert!(c.check().unwrap().errors.is_empty());
}

#[test]
fn explicit_catalog_id_resolves_an_offline_ambiguous_public_code() {
    let dir = directory();
    let file = dir.path().join("ambiguous.json");
    let t = "2024-01-01T00:00:00.003+0000";
    let first = station("1", &[(t, Some(2.))]);
    let mut second = station("1", &[(t, Some(9.))]);
    second["id"] = json!(22);
    second["medicoes"][0]["id"]["horEstacao"] = json!(22);
    fs::write(&file, serde_json::to_vec(&vec![first, second]).unwrap()).unwrap();
    let r = request(Source::AnaTelemetry);
    let mut c = Collection::create(dir.path().join("out")).unwrap();
    let report =
        acquisition::import_with_options(&mut c, &r, &file, dir.path(), &Default::default())
            .unwrap();
    assert!(report.has_failures());
    assert!(c.list().unwrap().is_empty());
    let mut options = AcquisitionOptions::default();
    options.filter.catalog_ids = vec!["22".into()];
    let report = acquisition::import_with_options(&mut c, &r, &file, dir.path(), &options).unwrap();
    assert!(!report.has_failures());
    assert_eq!(
        c.read("ana/telemetry-json/1/water_level", &Default::default())
            .unwrap()
            .values,
        [Some(9.)]
    );
}

#[test]
fn cli_reports_partial_failures_and_exposes_netcdf_inventory_coverage_and_checks() {
    use std::process::Command;
    let dir = directory();
    let file = dir.path().join("native.json");
    let out = dir.path().join("collection");
    let reports = dir.path().join("reports");
    let inputs = dir.path().join("inputs");
    let t = "2024-01-01T00:00:00.000+0000";
    fs::write(
        &file,
        serde_json::to_vec(&vec![
            station("1", &[(t, Some(0.))]),
            station("2", &[(t, Some(1.)), (t, Some(2.))]),
        ])
        .unwrap(),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_chua"))
        .args([
            "import",
            "--source",
            "ana-hidroweb",
            "--variables",
            "water_level",
            "--start",
            "2024-01-01",
            "--end",
            "2024-01-01",
            "--states",
            "RS",
            "--file",
        ])
        .arg(&file)
        .arg("--collection")
        .arg(&out)
        .arg("--downloads")
        .arg(&inputs)
        .arg("--report-dir")
        .arg(&reports)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["samples"], 1);
    assert_eq!(report["issues"][0]["outcome"], "failed");
    assert!(reports.join("coverage.csv").is_file());
    let inventory = Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(["list", "--files", "--collection"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(inventory.status.success());
    let files: Value = serde_json::from_slice(&inventory.stdout).unwrap();
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert!(files[0]["path"].as_str().unwrap().ends_with(".nc"));
    let check = Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(["check", "--collection"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(check.status.success());
    let coverage = Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(["coverage", "--format", "csv", "--collection"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(coverage.status.success());
    assert!(
        String::from_utf8(coverage.stdout)
            .unwrap()
            .contains("valid_values")
    );
}

#[test]
fn malformed_bndmet_import_attributes_failure_to_product() {
    let dir = directory();
    let mut collection = Collection::create(dir.path().join("out")).unwrap();
    let file = dir.path().join("bad.json");
    fs::write(&file, b"invalid").unwrap();
    let mut r = request(Source::Bndmet);
    r.variables = vec!["wind_speed".into()];
    r.stations = vec!["A001".into()];
    let report = acquisition::import_with_options(
        &mut collection,
        &r,
        &file,
        dir.path(),
        &Default::default(),
    )
    .unwrap();
    assert!(report.has_failures());
    assert_eq!(report.issues[0].variable.as_deref(), Some("wind_speed"));
    assert_eq!(report.issues[0].station.as_deref(), Some("A001"));
    assert!(collection.list().unwrap().is_empty());
}

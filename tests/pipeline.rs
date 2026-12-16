use chua::{
    acquisition::{self, DateRange, Request, Source},
    store::{Collection, Selection, TimeBasis, Timezone},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn range(start: &str, end: &str) -> DateRange {
    DateRange::new(start.parse().unwrap(), end.parse().unwrap()).unwrap()
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
fn directory() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("runs")
        .join(format!(
            "pipeline-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn inmet_import_slice_analyze_and_export() {
    let dir = directory();
    let mut collection = Collection::create(&dir).unwrap();
    let mut request = Request::new(Source::InmetAutomatic, range("2025-01-01", "2025-01-01"));
    request.stations = vec!["A001".into()];
    request.variables = vec!["rain".into()];
    assert!(
        acquisition::import_file(&mut collection, &request, &fixture("inmet-2025-a001.csv"))
            .is_err()
    );
    assert!(collection.list().unwrap().is_empty());
    request.variables.clear();
    let report =
        acquisition::import_file(&mut collection, &request, &fixture("inmet-2025-a001.csv"))
            .unwrap();
    assert_eq!(report.batches, 17);
    let rain = collection
        .read("inmet/automatic/A001/precipitation", &Selection::default())
        .unwrap();
    assert_eq!(rain.times[0], "2025-01-01T00:00:00Z");
    assert_eq!(rain.values, vec![Some(0.0), Some(0.0)]);
    let radiation = collection
        .read(
            "inmet/automatic/A001/radiation_solar_surface_downward",
            &Selection::default(),
        )
        .unwrap();
    assert_eq!(radiation.values, vec![None, None]);
    let selected = Selection {
        start: Some("2025-01-01T01:00:00Z".into()),
        ..Default::default()
    };
    let summary =
        chua::analysis::summarize(&collection, "inmet/automatic/A001/precipitation", &selected)
            .unwrap();
    assert_eq!(summary.count, 1);
    assert_eq!(summary.mean, Some(0.0));
    let mut csv = Vec::new();
    collection
        .export_csv("inmet/automatic/A001/precipitation", &selected, &mut csv)
        .unwrap();
    assert_eq!(
        String::from_utf8(csv).unwrap(),
        "time,value\n2025-01-01T01:00:00Z,0\n"
    );
    acquisition::import_file(&mut collection, &request, &fixture("inmet-2025-a001.csv")).unwrap();
    assert_eq!(collection.list().unwrap()[0].samples, 2);
}

#[test]
fn ana_native_json_and_conventional_times_are_not_shifted_or_rounded() {
    let dir = directory();
    let mut collection = Collection::create(&dir).unwrap();
    let mut request = Request::new(Source::AnaTelemetry, range("2026-10-20", "2026-10-20"));
    request.stations = vec!["65310001".into()];
    acquisition::import_file(
        &mut collection,
        &request,
        &fixture("ana-telemetry-65310001.json"),
    )
    .unwrap();
    let block = collection
        .read(
            "ana/telemetry-json/65310001/precipitation",
            &Selection::default(),
        )
        .unwrap();
    assert_eq!(block.times[0], "2026-10-20T03:00:00.000+0000");
    assert_eq!(block.values[0], Some(0.0));
    let (batches, _) = acquisition::providers::ana::conventional::parse_csv(
        &std::fs::read(fixture("ana-74100000-cotas.csv")).unwrap(),
        "74100000",
        "water_level",
        range("2026-05-01", "2026-05-02"),
        Some(&"-03:00".parse().unwrap()),
    )
    .unwrap();
    assert!(!batches.is_empty());
    assert!(
        batches
            .iter()
            .all(|b| b.block.times[0] == "2026-05-01T17:00")
    );
    for batch in batches {
        batch.store(&mut collection).unwrap();
    }
    let (batches, _) = acquisition::providers::ana::conventional::parse_csv(
        &std::fs::read(fixture("ana-737039-chuvas.csv")).unwrap(),
        "737039",
        "precipitation",
        range("1984-05-01", "1984-05-31"),
        None,
    )
    .unwrap();
    assert!(!batches.is_empty());
    assert!(batches.iter().all(|b| b.block.times[0].len() == 10));
}

#[test]
fn extracted_station_parsers_keep_subhour_values_and_source_labels() {
    let r = range("2026-10-31", "2026-10-31");
    let xml=b"<DataTable><DadosHidrometereologicos><CodEstacao>001</CodEstacao><DataHora>2026-10-31T12:15:12.125-03:00</DataHora><Chuva>2.5</Chuva><Nivel>-1.25</Nivel><Vazao>0</Vazao></DadosHidrometereologicos></DataTable>";
    let batches = acquisition::providers::ana::telemetry_xml::parse(xml, "1", r, None).unwrap();
    let level = batches
        .iter()
        .find(|b| b.dataset.variable == "water_level")
        .unwrap();
    assert_eq!(level.block.values, [Some(-1.25)]);
    assert_eq!(level.block.times, ["2026-10-31T12:15:12.125-03:00"]);
    let ons=b"id_reservatorio;din_instante;val_vazaoafluente;val_vazaodefluente\nGAR;2026-10-31 23:59:00;-5;0\n";
    let batches =
        acquisition::providers::ons::hourly::parse(ons.as_slice(), &BTreeSet::new(), r).unwrap();
    assert_eq!(batches[0].block.times, ["2026-10-31 23:59:00"]);
    assert!(batches.iter().any(|b| b.block.values == [Some(-5.0)]));
    let bndmet = br#"[["2026-10-31T12:15:00-03:00",2],["2026-10-31T12:30:00-03:00",3]]"#;
    let batches = acquisition::providers::inmet::bndmet::parse(
        bndmet,
        "A001",
        acquisition::providers::inmet::bndmet::BndmetProduct::Rain,
        r,
        None,
    )
    .unwrap();
    assert_eq!(batches[0].block.values, [Some(2.0), Some(3.0)]);
}

#[test]
fn unzoned_provider_clocks_require_a_declaration_and_align_after_storage() {
    let r = range("2026-10-31", "2026-10-31");
    let xml = b"<DataTable><DadosHidrometereologicos><CodEstacao>001</CodEstacao><DataHora>2026-10-31T12:15:12.125</DataHora><Chuva>2.5</Chuva></DadosHidrometereologicos></DataTable>";
    let parse = acquisition::providers::ana::telemetry_xml::parse;
    assert!(
        parse(xml, "1", r, None)
            .unwrap_err()
            .to_string()
            .contains("source timezone")
    );
    let zone: Timezone = "America/Sao_Paulo".parse().unwrap();
    let batches = parse(xml, "1", r, Some(&zone)).unwrap();
    let mut c = Collection::create(directory()).unwrap();
    for batch in batches {
        assert_eq!(
            batch.dataset.time_basis,
            TimeBasis::LocalDateTime {
                timezone: zone.clone()
            }
        );
        batch.store(&mut c).unwrap();
        let native = c.read(&batch.dataset.id, &Selection::default()).unwrap();
        let aligned = chua::analysis::align_time(
            &c.dataset(&batch.dataset.id).unwrap(),
            &native,
            &chua::analysis::AlignmentOptions::new(Timezone::utc()),
        )
        .unwrap();
        let chua::analysis::AlignedTime::Instant { at, .. } = &aligned.times[0] else {
            panic!("expected timestamp")
        };
        assert_eq!(at.to_rfc3339(), "2026-10-31T15:15:12.125+00:00");
        assert_eq!(aligned.source_times, ["2026-10-31T12:15:12.125"]);
        assert_eq!(aligned.values, batch.block.values);
    }
    let aware = String::from_utf8(xml.to_vec())
        .unwrap()
        .replace("12.125</DataHora>", "12.125-03:00</DataHora>");
    assert!(parse(aware.as_bytes(), "1", r, Some(&zone)).is_err());
    let parse = acquisition::providers::inmet::bndmet::parse;
    let product = acquisition::providers::inmet::bndmet::BndmetProduct::Rain;
    let json = br#"[["2026-10-31T12:15:00",2]]"#;
    assert!(parse(json, "A001", product, r, None).is_err());
    assert_eq!(
        parse(json, "A001", product, r, Some(&zone)).unwrap()[0]
            .dataset
            .time_basis,
        TimeBasis::LocalDateTime { timezone: zone }
    );
    let mut request = Request::new(Source::InmetAutomatic, r);
    request.source_timezone = Some(Timezone::utc());
    assert!(acquisition::import_file(&mut c, &request, &fixture("inmet-2025-a001.csv")).is_err());
}

#[test]
fn conventional_rain_stays_date_only_and_zip_selection_skips_unselected_clocks() {
    use std::io::Write;
    let level = std::fs::read(fixture("ana-74100000-cotas.csv")).unwrap();
    assert!(
        acquisition::providers::ana::conventional::parse_csv(
            &level,
            "74100000",
            "water_level",
            range("2026-05-01", "2026-05-02"),
            None
        )
        .unwrap_err()
        .to_string()
        .contains("source timezone")
    );
    let dir = directory();
    let path = dir.join("source.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, data) in [
        (
            "737039_Chuvas.csv",
            std::fs::read(fixture("ana-737039-chuvas.csv")).unwrap(),
        ),
        ("737039_Cotas.csv", level),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&data).unwrap();
    }
    zip.finish().unwrap();
    let mut c = Collection::create(dir.join("collection")).unwrap();
    let mut request = Request::new(Source::AnaConventional, range("1984-05-01", "1984-05-31"));
    request.stations = vec!["737039".into()];
    request.variables = vec!["precipitation".into()];
    let report = acquisition::import_file(&mut c, &request, &path).unwrap();
    assert!(report.samples > 0);
    assert!(
        c.list()
            .unwrap()
            .iter()
            .all(|e| e.dataset.time_basis == TimeBasis::calendar_dates())
    );
}

#[test]
fn forecasts_preserve_native_accumulations_units_and_grid_windows() {
    for (name, units) in [("ecmwf", "m"), ("noaa", "kg m^-2")] {
        let batches = (if name == "ecmwf" {
            acquisition::providers::ecmwf::ifs::parse_file
        } else {
            acquisition::providers::noaa::gfs::parse_file
        })(
            &fixture(&format!("forecast/{name}.grib2")),
            [-0.1, -0.1, 0.35, 0.35],
        )
        .unwrap();
        assert_eq!(batches.len(), 2);
        assert!(batches.iter().all(|b| b.dataset.units == units));
        assert_eq!(batches[0].block.shape(), [1, 2, 2]);
        assert!(
            batches[1]
                .block
                .values
                .iter()
                .flatten()
                .any(|v| *v > 0.0025 && *v < 0.01)
        );
        let dir = directory();
        let mut c = Collection::create(dir.join("collection")).unwrap();
        let source = if name == "ecmwf" {
            Source::Ecmwf
        } else {
            Source::Noaa
        };
        let day = &batches[0].block.times[0][..10];
        let mut request = Request::new(source, range(day, day));
        request.bbox = Some([-0.1, -0.1, 0.35, 0.35]);
        let file = fixture(&format!("forecast/{name}.grib2"));
        let report =
            acquisition::import_with_options(&mut c, &request, &file, &dir, &Default::default())
                .unwrap();
        assert_eq!(report.samples, 2);
        assert_eq!(report.files_written, 1);
        let stored = c.read(&batches[0].dataset.id, &Default::default()).unwrap();
        assert_eq!(
            stored.times,
            batches
                .iter()
                .flat_map(|b| b.block.times.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            stored.values,
            batches
                .iter()
                .flat_map(|b| b.block.values.clone())
                .collect::<Vec<_>>()
        );
        let mut outside = request;
        outside.range = range("2000-01-01", "2000-01-01");
        let report =
            acquisition::import_with_options(&mut c, &outside, &file, &dir, &Default::default())
                .unwrap();
        assert_eq!((report.samples, report.files_written), (0, 0));
    }
    assert!(
        acquisition::providers::noaa::gfs::parse_file(
            &fixture("forecast/noaa-changed-grid.grib2"),
            [-0.1, -0.1, 0.35, 0.35]
        )
        .is_err()
    );
    let mut c = Collection::create(directory()).unwrap();
    let mut request = Request::new(Source::Noaa, range("2026-07-21", "2026-07-21"));
    request.bbox = Some([-0.1, -0.1, 0.35, 0.35]);
    let report =
        acquisition::import_file(&mut c, &request, &fixture("forecast/noaa.grib2")).unwrap();
    assert_eq!(report.samples, 0);
    assert!(c.list().unwrap().is_empty());
}

#[test]
fn imerg_reads_native_half_hour_rate_and_reorders_axes_without_aggregation() {
    let dir = directory();
    let path = dir.join("source.HDF5");
    let file = rust_hdf5::H5File::create(&path).unwrap();
    let group = file.create_group("Grid").unwrap();
    let lat = group
        .new_dataset::<f32>()
        .shape([1800])
        .create("lat")
        .unwrap();
    lat.write_raw(
        &(0..1800)
            .map(|i| (-89.95 + i as f64 * 0.1) as f32)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let lon = group
        .new_dataset::<f32>()
        .shape([3600])
        .create("lon")
        .unwrap();
    lon.write_raw(
        &(0..3600)
            .map(|i| (-179.95 + i as f64 * 0.1) as f32)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let rain = group
        .new_dataset::<f32>()
        .shape([1, 3600, 1800])
        .chunk(&[1, 16, 16])
        .fill_value(-9999.0)
        .create("precipitation")
        .unwrap();
    rain.new_attr::<f32>()
        .create("_FillValue")
        .unwrap()
        .write_numeric(&-9999.0f32)
        .unwrap();
    rain.set_attr_typed(
        "units",
        rust_hdf5::DatatypeMessage::FixedString {
            size: 5,
            padding: 1,
            charset: 1,
        },
        b"mm/hr".to_vec(),
    )
    .unwrap();
    rain.write_slice(&[0, 1800, 900], &[1, 2, 2], &[2.0f32, -9999.0, 0.0, -1.0])
        .unwrap();
    drop(rain);
    drop(group);
    drop(lat);
    drop(lon);
    file.close().unwrap();
    let batch = acquisition::providers::nasa::imerg_early::parse_file(
        &path,
        "2026-01-01T00:00:00Z".parse().unwrap(),
        [0.0, 0.0, 0.2, 0.2],
    )
    .unwrap();
    assert_eq!(batch.block.shape(), [1, 2, 2]);
    assert_eq!(batch.block.values, [Some(2.0), Some(0.0), None, Some(-1.0)]);
    assert_eq!(batch.dataset.units, "mm/hr");
    let mut collection = Collection::create(dir.join("collection")).unwrap();
    let mut request = Request::new(Source::Imerg, range("2026-01-01", "2026-01-01"));
    request.cycle = Some("2026-01-01T00:00:00Z".parse().unwrap());
    request.bbox = Some([0.0, 0.0, 0.2, 0.2]);
    let report = acquisition::import_with_options(
        &mut collection,
        &request,
        &path,
        &dir,
        &Default::default(),
    )
    .unwrap();
    assert_eq!((report.samples, report.files_written), (1, 1));
    assert_eq!(
        collection
            .read(&batch.dataset.id, &Selection::default())
            .unwrap(),
        batch.block
    );
}

#[test]
fn inmet_zip_empty_scopes_and_changed_unit_spelling_are_supported() {
    use std::io::Write;
    let dir = directory();
    let path = dir.join("source.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    zip.start_file(
        "INMET_CO_DF_A001_BRASILIA_2025.CSV",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(&std::fs::read(fixture("inmet-2025-a001.csv")).unwrap())
        .unwrap();
    zip.finish().unwrap();
    let stations = std::collections::HashSet::from(["A001".to_owned()]);
    let mut emitted = false;
    let found = acquisition::providers::inmet::automatic::parse_zip(
        std::fs::File::open(&path).unwrap(),
        Some(&stations),
        range("2024-01-01", "2024-01-01"),
        |_| {
            emitted = true;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(found, stations);
    assert!(!emitted);
    let bytes = std::fs::read(fixture("inmet-2025-a001.csv")).unwrap();
    let changed = bytes
        .windows(2)
        .enumerate()
        .filter(|(_, s)| *s == b"mB")
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    assert!(!changed.is_empty());
    let mut updated_bytes = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"(mB)") {
            updated_bytes.extend_from_slice(b"(hPa)");
            i += 4;
        } else {
            updated_bytes.push(bytes[i]);
            i += 1;
        }
    }
    let r = range("2025-01-01", "2025-01-01");
    let original = acquisition::providers::inmet::automatic::parse_csv(
        bytes.as_slice(),
        "fixture",
        Some(&stations),
        r,
    )
    .unwrap();
    let updated = acquisition::providers::inmet::automatic::parse_csv(
        updated_bytes.as_slice(),
        "fixture",
        Some(&stations),
        r,
    )
    .unwrap();
    let mut c = Collection::create(dir.join("collection")).unwrap();
    for b in original.into_iter().chain(updated) {
        b.store(&mut c).unwrap();
    }
    assert_eq!(c.list().unwrap().len(), 17);
}

#[test]
fn uniplu_br_original_archive_keeps_native_networks_clocks_and_values() {
    let dir = directory();
    let mut collection = Collection::create(&dir).unwrap();
    let mut request = Request::new(Source::UnipluBr, range("1961-01-01", "1961-01-03"));
    request.variables = vec!["precipitation".into()];
    let file = fixture("uniplu-br/AC_1961.zip");
    let report = acquisition::import_file(&mut collection, &request, &file).unwrap();
    assert!(report.samples > 0);
    let entries = collection.list().unwrap();
    assert_eq!(entries.len(), 2);
    let networks: BTreeSet<_> = entries
        .iter()
        .map(|e| e.dataset.attributes["network"].as_str())
        .collect();
    assert_eq!(
        networks,
        ["Hidroweb diário", "INMET diário"].into_iter().collect()
    );
    for entry in &entries {
        assert_eq!(
            entry.dataset.time_basis,
            TimeBasis::LocalDateTime {
                timezone: Timezone::FixedOffset(-18000)
            }
        );
        assert_eq!(entry.dataset.attributes["time_step"], "1440");
        let station = entry.dataset.station.as_ref().unwrap();
        assert!(entry.dataset.id.contains(&format!("/{}/", station.code)));
        assert!(
            entry
                .dataset
                .id
                .contains(&entry.dataset.attributes["network"])
        );
        assert!(entry.dataset.id.contains("cadence=1440"));
        assert!(station.latitude.is_some() && station.longitude.is_some());
        let data = collection
            .read(&entry.dataset.id, &Selection::default())
            .unwrap();
        assert!(
            data.times
                .iter()
                .all(|t| t.ends_with("T00:00:00.000000000"))
        );
        assert!(data.times.iter().all(|t| t[..10] <= *"1961-01-03"));
    }
    acquisition::import_file(&mut collection, &request, &file).unwrap();
    assert_eq!(
        collection
            .list()
            .unwrap()
            .iter()
            .map(|e| e.samples)
            .sum::<usize>(),
        report.samples
    );
    request.stations = vec![entries[0].dataset.station.as_ref().unwrap().code.clone()];
    let selected = directory();
    let mut selected = Collection::create(selected).unwrap();
    acquisition::import_file(&mut selected, &request, &file).unwrap();
    assert_eq!(selected.list().unwrap().len(), 1);
}

#[test]
fn captured_gfs_fields_preserve_decoder_coordinates_and_valid_zero() {
    let bbox = [-55., -30., -54.5, -29.5];
    for lead in ["006", "009"] {
        let path = fixture(&format!("forecast/noaa-20261204-00-f{lead}.grib2"));
        let batches = acquisition::providers::noaa::gfs::parse_file(&path, bbox).unwrap();
        assert_eq!(batches.len(), 2);
        for batch in &batches {
            assert_eq!(batch.block.axes[1].values, [-55., -54.75, -54.5]);
            assert_eq!(batch.dataset.units, "kg m^-2");
            assert_eq!(batch.block.values, vec![Some(0.); 9]);
        }
        let origins = batches
            .iter()
            .map(|b| b.dataset.attributes["interval_start"].clone())
            .collect::<Vec<_>>();
        if lead == "006" {
            assert!(origins.iter().all(|at| at == "2026-12-04T00:00:00+00:00"));
        } else {
            assert!(origins.contains(&"2026-12-04T06:00:00+00:00".into()));
            assert!(origins.contains(&"2026-12-04T00:00:00+00:00".into()));
        }
    }
}

#[test]
fn forecast_reader_uses_native_metres_under_explicit_normalization_scope() {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            terrio::config::pop_scope();
        }
    }
    terrio::config::push_scope(std::collections::HashMap::from([(
        "GRIB_NORMALIZE_UNITS".into(),
        Some("YES".into()),
    )]));
    let _restore = Restore;
    let batches = acquisition::providers::ecmwf::ifs::parse_file(
        &fixture("forecast/ecmwf.grib2"),
        [-0.1, -0.1, 0.35, 0.35],
    )
    .unwrap();
    let batch = &batches[0];
    assert_eq!(batch.dataset.units, "m");
    let y = batch.block.axes[0]
        .values
        .iter()
        .position(|v| *v == 0.)
        .unwrap();
    let x = batch.block.axes[1]
        .values
        .iter()
        .position(|v| *v == 0.)
        .unwrap();
    assert!(
        (batch.block.values[y * batch.block.axes[1].values.len() + x].unwrap() - 0.001).abs()
            < 1e-9
    );
}

#[test]
fn forecast_single_cell_crop_retains_half_degree_footprint() {
    let batches = acquisition::providers::noaa::gfs::parse_file(
        &fixture("forecast/noaa-half-degree.grib2"),
        [0.3, 0.3, 0.4, 0.4],
    )
    .unwrap();
    for batch in batches {
        let spacing = batch.dataset.geographic_spacing().unwrap().unwrap();
        assert_eq!(spacing.longitude_degrees, 0.5);
        assert_eq!(spacing.latitude_degrees, 0.5);
        assert_eq!(batch.block.axes[0].values, [0.5]);
        assert_eq!(batch.block.axes[1].values, [0.5]);
        assert_eq!(batch.block.values.len(), 1);
        assert!(batch.block.values[0].unwrap() > 0.0);
    }
}

#[test]
fn ons_review_retains_native_conflicts_and_reports_invalid_measurements() {
    use acquisition::providers::ons::hourly::{OnsRecordPolicy, parse_with_policy};
    let bytes = b"id_reservatorio;din_instante;val_vazaoafluente;val_vazaodefluente\nR;2026-11-22 01:00:00;-3.5;0\nR;2026-11-22 02:00:00;bad;NaN\nR;2026-11-22 03:00:00;2;1\nR;2026-11-22 03:00:00;3;1\nR;2026-11-22 23:59:00;4;0\nR;2026-11-23 00:00:00;5;0\n";
    let range =
        acquisition::DateRange::new("2026-11-22".parse().unwrap(), "2026-11-23".parse().unwrap())
            .unwrap();
    assert!(
        parse_with_policy(
            bytes.as_slice(),
            &Default::default(),
            range,
            OnsRecordPolicy::Strict
        )
        .is_err()
    );
    let result = parse_with_policy(
        bytes.as_slice(),
        &Default::default(),
        range,
        OnsRecordPolicy::Review,
    )
    .unwrap();
    assert_eq!(result.invalid_measurements.len(), 2);
    let values = |variable: &str, time: &str| {
        result
            .batches
            .iter()
            .filter(|b| b.dataset.variable == variable)
            .flat_map(|b| b.block.times.iter().zip(&b.block.values))
            .filter(|(at, _)| at.starts_with(time))
            .map(|(_, v)| *v)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        values("discharge_inflow", "2026-11-22 01:00:00"),
        [Some(-3.5)]
    );
    assert_eq!(
        values("discharge_outflow", "2026-11-22 01:00:00"),
        [Some(0.0)]
    );
    assert_eq!(values("discharge_inflow", "2026-11-22 02:00:00"), [None]);
    assert_eq!(
        values("discharge_inflow", "2026-11-22 03:00:00"),
        [Some(2.0), Some(3.0)]
    );
    assert_eq!(
        values("discharge_inflow", "2026-11-22 23:59:00"),
        [Some(4.0)]
    );
    assert_eq!(
        values("discharge_inflow", "2026-11-23 00:00:00"),
        [Some(5.0)]
    );
}

use chrono::NaiveDate;
use chua::{
    acquisition::providers::ana::inspection::{InspectionFiles, import},
    store::{Collection, ana::InspectionFormat},
};
use std::path::{Path, PathBuf};

const STATION: &str = "74100000";
const HIDROWEB: InspectionFormat = InspectionFormat::HidrowebCsv;
const MDB: InspectionFormat = InspectionFormat::MdbCsv;

fn collection() -> tempfile::TempDir {
    let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    tempfile::tempdir_in(runs).unwrap()
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
fn day(s: &str) -> Option<NaiveDate> {
    Some(s.parse().unwrap())
}

#[test]
fn imports_native_rows_and_uses_inclusive_validity_and_source_identity() {
    let dir = collection();
    let c = Collection::create(dir.path()).unwrap();
    {
        let before = Collection::open(dir.path()).unwrap();
        assert!(before.ana_inspection_stations().unwrap().is_empty());
        assert!(
            before
                .ana_inspection(STATION, None, None)
                .unwrap()
                .gaugings
                .is_empty()
        );
        assert!(!dir.path().join("ana-inspection.sqlite").exists());
    }
    let gaugings = fixture("ana-74100000-resumodescarga.csv");
    let curves = fixture("ana-inspection/curves.csv");
    let surveys = fixture("ana-inspection/surveys.csv");
    let points = fixture("ana-inspection/points.csv");
    let orphaned = import(
        &c,
        MDB,
        InspectionFiles {
            points: Some(&points),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(orphaned.unmatched_points, 5);
    assert_eq!(orphaned.unmatched_survey_ids, ["2084", "9010"]);
    assert!(
        c.ana_survey_points(STATION, MDB, "2084")
            .unwrap()
            .is_empty()
    );

    for _ in 0..2 {
        let report = import(
            &c,
            HIDROWEB,
            InspectionFiles {
                gaugings: Some(&gaugings),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.gaugings, 3);
        let report = import(
            &c,
            MDB,
            InspectionFiles {
                curves: Some(&curves),
                surveys: Some(&surveys),
                points: Some(&points),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.rating_segments, 3);
        assert_eq!(report.surveys, 2);
        assert_eq!(report.points, 5);
        assert_eq!(report.unmatched_points, 1);
        assert_eq!(report.unmatched_survey_ids, ["9010"]);
    }

    let read = Collection::open(dir.path()).unwrap();
    assert_eq!(read.ana_inspection_stations().unwrap(), [STATION]);
    assert!(
        read.list().unwrap().is_empty(),
        "inspection adds no scalar datasets"
    );
    let all = read.ana_inspection(STATION, None, None).unwrap();
    assert_eq!(all.gaugings.len(), 3);
    assert_eq!(all.surveys.len(), 2);
    let coincident = read
        .ana_inspection(STATION, day("2018-02-23"), day("2018-02-23"))
        .unwrap();
    assert_eq!(coincident.gaugings.len(), 2);
    let gauging = &coincident.gaugings[0];
    assert_eq!(gauging.time.unwrap().to_string(), "10:53:00");
    assert_eq!(gauging.number.as_deref(), Some("233"));
    assert_eq!(gauging.discharge_m3_s, Some(1630.0));
    assert_eq!(gauging.width_m, Some(567.0));
    assert_eq!(gauging.instrument.as_deref(), Some("4"));
    assert_eq!(gauging.fields["Hora"], "01/01/1900 10:53");
    assert_ne!(gauging.id, coincident.gaugings[1].id);
    assert_eq!(coincident.rating_segments.len(), 3);
    let curve = &coincident.rating_segments[0];
    assert_eq!(curve.number, "02/03");
    assert_eq!(
        (curve.a, curve.h0, curve.n),
        (Some(628.2628), Some(0.54), Some(1.366))
    );
    assert_eq!(coincident.rating_segments[2].polynomial[2], Some(0.02));
    assert_eq!(coincident.rating_segments[2].end, None);
    assert_eq!(
        read.ana_inspection(STATION, day("2025-12-31"), day("2025-12-31"))
            .unwrap()
            .rating_segments
            .len(),
        3
    );
    assert_eq!(
        read.ana_inspection(STATION, day("2026-01-01"), None)
            .unwrap()
            .rating_segments
            .len(),
        1
    );
    assert!(
        read.ana_inspection(STATION, day("2018-02-24"), day("2018-02-23"))
            .is_err()
    );

    let profile = read.ana_survey_points(STATION, MDB, "2084").unwrap();
    assert_eq!(
        profile
            .iter()
            .map(|p| (p.order, p.distance_m, p.elevation_cm))
            .collect::<Vec<_>>(),
        [
            (1, Some(0.0), Some(1186.0)),
            (2, Some(10.0), Some(1143.0)),
            (3, Some(10.0), Some(1145.0)),
            (4, Some(25.0), Some(1134.0))
        ]
    );
    assert_eq!(profile[2].fields["RegistroID"], "2084.000");
    assert!(
        read.ana_survey_points(STATION, MDB, "2085")
            .unwrap()
            .is_empty()
    );
    assert!(
        read.ana_survey_points("00000001", MDB, "2084")
            .unwrap()
            .is_empty()
    );
    assert_eq!(all.surveys[1].time.unwrap().to_string(), "16:45:40.125");
    assert!(
        import(
            &read,
            MDB,
            InspectionFiles {
                points: Some(&points),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn packed_profiles_and_corrected_public_exports_update_by_source_identity() {
    let dir = collection();
    let c = Collection::create(dir.path()).unwrap();
    let output = dir.path().join("correction.csv");
    let surveys = fixture("ana-inspection/hidroweb-surveys.csv");
    let report = import(
        &c,
        HIDROWEB,
        InspectionFiles {
            surveys: Some(&surveys),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.points, 6);
    let records = c.ana_inspection(STATION, None, None).unwrap();
    let survey = &records.surveys[1];
    assert_eq!(survey.number.as_deref(), Some("60"));
    let source_id = &survey.id;
    let packed = c.ana_survey_points(STATION, HIDROWEB, source_id).unwrap();
    assert_eq!(packed[0].distance_m, Some(25.08));
    assert_eq!(packed[0].elevation_cm, Some(-95.0));

    let raw = std::fs::read_to_string(surveys).unwrap();
    let corrected = raw.replace("25,08,-95", "25,08,-99");
    std::fs::write(&output, corrected).unwrap();
    import(
        &c,
        HIDROWEB,
        InspectionFiles {
            surveys: Some(&output),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        c.ana_inspection(STATION, None, None).unwrap().surveys.len(),
        2
    );
    assert_eq!(
        c.ana_survey_points(STATION, HIDROWEB, source_id).unwrap()[0].elevation_cm,
        Some(-99.0)
    );

    std::fs::write(&output, raw.replace("221,62,-127", "invalid")).unwrap();
    assert!(
        import(
            &c,
            HIDROWEB,
            InspectionFiles {
                surveys: Some(&output),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(
        c.ana_survey_points(STATION, HIDROWEB, source_id).unwrap()[0].elevation_cm,
        Some(-99.0)
    );

    let no_points = raw.replace("\"25,08,-95|218,84,-137|221,62,-127|\"", "");
    std::fs::write(&output, no_points).unwrap();
    import(
        &c,
        HIDROWEB,
        InspectionFiles {
            surveys: Some(&output),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        c.ana_survey_points(STATION, HIDROWEB, source_id)
            .unwrap()
            .is_empty()
    );

    let raw = "EstacaoCodigo;NivelConsistencia;PeriodoValidadeInicio;PeriodoValidadeFim;NumeroCurva;TipoCurva;TipoEquacao;CotaMinima;CotaMaxima;CoefA;CoefH0;CoefN\n74100000;1;01/02/2018;;01/01;1;1;100;300;365;0,54;2,0\n";
    std::fs::write(&output, raw).unwrap();
    import(
        &c,
        HIDROWEB,
        InspectionFiles {
            curves: Some(&output),
            ..Default::default()
        },
    )
    .unwrap();
    let curve_id = c
        .ana_inspection(STATION, None, None)
        .unwrap()
        .rating_segments
        .remove(0)
        .id;
    std::fs::write(&output, raw.replace("2018;;", "2018;02/02/2018;")).unwrap();
    import(
        &c,
        HIDROWEB,
        InspectionFiles {
            curves: Some(&output),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        c.ana_inspection(STATION, day("2018-02-03"), None)
            .unwrap()
            .rating_segments
            .is_empty()
    );
    let records = c.ana_inspection(STATION, None, None).unwrap();
    assert_eq!(records.rating_segments.len(), 1);
    assert_eq!(records.rating_segments[0].id, curve_id);

    let mut raw = std::fs::read(fixture("ana-74100000-resumodescarga.csv")).unwrap();
    std::fs::write(&output, &raw).unwrap();
    let files = || InspectionFiles {
        gaugings: Some(&output),
        ..Default::default()
    };
    import(&c, HIDROWEB, files()).unwrap();
    let offset = raw.windows(6).position(|part| part == b"1630,0").unwrap();
    raw[offset..offset + 6].copy_from_slice(b"1650,0");
    std::fs::write(&output, raw).unwrap();
    import(&c, HIDROWEB, files()).unwrap();
    let records = c
        .ana_inspection(STATION, day("2018-02-23"), day("2018-02-23"))
        .unwrap();
    assert_eq!(records.gaugings.len(), 2);
    assert_eq!(records.gaugings[0].discharge_m3_s, Some(1650.0));
}

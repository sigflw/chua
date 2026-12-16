//! CAMELS-BR 1.2 native daily tables and gauge metadata.
use crate::acquisition::{Batch, Request, SeriesBuilder};
use crate::store::{Station, TimeBasis};
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, Write},
    path::Path,
};

const BASE: &str = "https://zenodo.org/records/15025488/files";
const CHUNK: usize = 366;
const MAX_MEMBER: u64 = 32 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
struct Group {
    name: &'static str,
    columns: &'static [(&'static str, &'static str)],
}
const GROUPS: &[Group] = &[
    Group {
        name: "02_CAMELS_BR_streamflow_all_catchments",
        columns: &[
            ("streamflow_m3s", "discharge"),
            ("qual_control_by_ana", "quality_control"),
            ("qual_flag", "quality_flag"),
        ],
    },
    Group {
        name: "03_CAMELS_BR_streamflow_selected_catchments",
        columns: &[
            ("streamflow_m3s", "discharge"),
            ("streamflow_mm", "runoff_depth"),
            ("qual_control_by_ana", "quality_control"),
            ("qual_flag", "quality_flag"),
        ],
    },
    Group {
        name: "04_CAMELS_BR_streamflow_simulated",
        columns: &[("simulated_streamflow_m3s", "discharge_simulated")],
    },
    Group {
        name: "05_CAMELS_BR_precipitation",
        columns: &[
            ("p_brdwgd", "precipitation"),
            ("p_chirps", "precipitation"),
            ("p_cpc", "precipitation"),
            ("p_era5land", "precipitation"),
            ("p_mswep", "precipitation"),
        ],
    },
    Group {
        name: "06_CAMELS_BR_actual_evapotransp",
        columns: &[
            ("aet_gleam", "evapotranspiration_actual"),
            ("aet_era5land", "evapotranspiration_actual"),
            ("aet_mgb", "evapotranspiration_actual"),
        ],
    },
    Group {
        name: "07_CAMELS_BR_potential_evapotransp",
        columns: &[
            ("pet_gleam", "evapotranspiration_potential"),
            ("pet_era5land", "evapotranspiration_potential"),
        ],
    },
    Group {
        name: "08_CAMELS_BR_reference_evapotransp",
        columns: &[("eto_brdwgd", "evapotranspiration_reference")],
    },
    Group {
        name: "09_CAMELS_BR_temperature",
        columns: &[
            ("tmax_cpc", "temperature_air_max"),
            ("tmax_era5land", "temperature_air_max"),
            ("tmax_brdwgd", "temperature_air_max"),
            ("tmean_era5land", "temperature_air_mean"),
            ("tmin_cpc", "temperature_air_min"),
            ("tmin_era5land", "temperature_air_min"),
            ("tmin_brdwgd", "temperature_air_min"),
        ],
    },
    Group {
        name: "10_CAMELS_BR_soil_moisture",
        columns: &[
            ("sm_surface_gleam", "soil_moisture_surface"),
            ("sm_rootzone_gleam", "soil_moisture_root_zone"),
            ("sm_layer1_era5land", "soil_moisture_layer_1"),
            ("sm_layer2_era5land", "soil_moisture_layer_2"),
            ("sm_layer3_era5land", "soil_moisture_layer_3"),
            ("sm_layer4_era5land", "soil_moisture_layer_4"),
        ],
    },
    Group {
        name: "11_CAMELS_BR_precipitation_ana_gauges",
        columns: &[
            ("p_ana_gauge", "precipitation"),
            ("qual_control_by_ana", "quality_control"),
            ("qual_flag", "quality_flag"),
        ],
    },
];
type Stations = BTreeMap<String, Station>;

pub(crate) fn validate(r: &Request) -> Result<()> {
    r.reject_source_timezone()?;
    ensure!(
        r.pressure_levels.is_empty(),
        "CAMELS-BR has no pressure levels"
    );
    ensure!(
        r.cycle.is_none() && r.bbox.is_none(),
        "CAMELS-BR accepts station selection, not cycle or bbox"
    );
    for v in &r.variables {
        ensure!(
            GROUPS
                .iter()
                .any(|g| g.columns.iter().any(|(_, code)| code == v)),
            "unsupported CAMELS-BR variable {v:?}"
        );
    }
    ensure!(
        r.stations
            .iter()
            .all(|s| (5..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())),
        "CAMELS-BR station codes must be 5–8 digits"
    );
    Ok(())
}
fn wanted(r: &Request, variable: &str) -> bool {
    r.variables.is_empty() || r.variables.iter().any(|v| v == variable)
}
fn units(v: &str) -> &'static str {
    if v.ends_with("m3s") {
        "m3/s"
    } else if v.starts_with("tmax_") || v.starts_with("tmin_") || v.starts_with("tmean_") {
        "degC"
    } else if v.starts_with("sm_") {
        "m3/m3"
    } else if v.starts_with("qual_") {
        "1"
    } else {
        "mm/day"
    }
}
fn builder(
    g: &Group,
    station: &str,
    (native, code): (&str, &str),
    metadata: &Stations,
) -> SeriesBuilder {
    let product = g.name.split_once("CAMELS_BR_").unwrap().1.replace('_', "-");
    let mut id = format!("camels-br/{product}/{station}/{code}");
    let source = (g
        .columns
        .iter()
        .filter(|(_, candidate)| *candidate == code)
        .count()
        > 1)
    .then(|| native.split_once('_').unwrap().1);
    if let Some(source) = source {
        id.push('/');
        id.push_str(source);
    }
    let mut b = SeriesBuilder::new(
        &id,
        "camels-br",
        &product,
        station,
        code,
        units(native),
        "as_published",
        TimeBasis::CalendarDate {
            observation_day: None,
        },
    )
    .with_cadence(86_400);
    b.dataset
        .attributes
        .insert("source_variable".into(), native.into());
    if let Some(source) = source {
        b.dataset
            .attributes
            .insert("source_product".into(), source.into());
    }
    if let Some(s) = metadata.get(station) {
        b.dataset.station = Some(s.clone());
    }
    b
}
fn table(
    r: &Request,
    name: &str,
    input: impl Read,
    metadata: &Stations,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<bool> {
    let file = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid CAMELS-BR file name")?;
    let Some((station, _suffix)) = file.strip_suffix(".txt").and_then(|s| s.split_once('_')) else {
        return Ok(false);
    };
    if !station.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(false);
    }
    if !r.stations.is_empty() && !r.stations.iter().any(|s| s == station) {
        return Ok(true);
    }
    ensure!(
        (5..=8).contains(&station.len()),
        "invalid CAMELS-BR station code"
    );
    let mut lines = BufReader::new(input).lines();
    let header = lines.next().context("empty CAMELS-BR table")??;
    let columns: Vec<_> = header.split_whitespace().collect();
    ensure!(
        columns.starts_with(&["year", "month", "day"]),
        "invalid CAMELS-BR date columns"
    );
    let group = GROUPS
        .iter()
        .find(|g| {
            columns.len() == g.columns.len() + 3
                && g.columns
                    .iter()
                    .all(|(native, _)| columns[3..].iter().filter(|c| *c == native).count() == 1)
        })
        .context("unsupported CAMELS-BR 1.2 table schema")?;
    let selected: Vec<_> = columns[3..]
        .iter()
        .enumerate()
        .filter_map(|(i, native)| {
            group
                .columns
                .iter()
                .copied()
                .find(|(key, _)| key == native)
                .filter(|(_, code)| wanted(r, code))
                .map(|column| (i, column))
        })
        .collect();
    let mut builders: Vec<_> = selected
        .iter()
        .map(|(_, v)| builder(group, station, *v, metadata))
        .collect();
    let mut count = 0;
    let mut previous = None;
    for line in lines {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(
            fields.len() == columns.len(),
            "CAMELS-BR row width differs from header"
        );
        let date =
            NaiveDate::from_ymd_opt(fields[0].parse()?, fields[1].parse()?, fields[2].parse()?)
                .context("invalid CAMELS-BR date")?;
        ensure!(
            previous.is_none_or(|p| p < date),
            "CAMELS-BR dates must be strictly increasing"
        );
        previous = Some(date);
        if !r.range.contains(date) {
            continue;
        }
        let label = date.to_string();
        for ((i, _), b) in selected.iter().zip(&mut builders) {
            let raw = fields[i + 3];
            let value = if raw.eq_ignore_ascii_case("nan") {
                None
            } else {
                Some(
                    raw.parse::<f64>()
                        .context("invalid CAMELS-BR measurement")?,
                )
            };
            b.push(&label, value)?;
        }
        count += 1;
        if count == CHUNK {
            for ((_, v), b) in selected.iter().zip(&mut builders) {
                let full = std::mem::replace(b, builder(group, station, *v, metadata));
                emit(full.finish()?)?;
            }
            count = 0;
        }
    }
    for b in builders {
        if !b.is_empty() {
            emit(b.finish()?)?;
        }
    }
    Ok(true)
}
fn metadata(path: &Path, stations: &mut Stations) -> Result<()> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    use rusqlite::OptionalExtension;
    let table: Option<String> = db.query_row("SELECT table_name FROM gpkg_contents WHERE table_name IN ('location_gauges_streamflow','location_gauges_precipitation')", [], |row| row.get(0)).optional()?;
    let Some(table) = table else { return Ok(()) };
    let mut stmt = db.prepare(&format!(
        "SELECT gauge_id,gauge_name,gauge_lat,gauge_lon FROM {table}"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, f64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<f64>>(2)?,
            row.get::<_, Option<f64>>(3)?,
        ))
    })?;
    for row in rows {
        let (id, name, lat, lon) = row?;
        ensure!(
            id.is_finite() && id.fract() == 0.0 && (10000.0..=99999999.0).contains(&id),
            "invalid CAMELS-BR metadata gauge ID"
        );
        ensure!(
            lat.is_none_or(|v| v.is_finite() && (-90.0..=90.0).contains(&v))
                && lon.is_none_or(|v| v.is_finite() && (-180.0..=180.0).contains(&v)),
            "invalid CAMELS-BR metadata coordinates"
        );
        let code = format!("{id:.0}");
        let mut s = Station::new("camels-br", &code);
        s.name = name;
        s.latitude = lat;
        s.longitude = lon;
        stations.insert(code, s);
    }
    Ok(())
}
fn archive_metadata<R: Read + Seek>(
    z: &mut zip::ZipArchive<R>,
    stations: &mut Stations,
    scratch: &Path,
) -> Result<()> {
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        if !(f.name().ends_with("location_gauges_streamflow.gpkg")
            || f.name().ends_with("location_gauges_precipitation.gpkg"))
        {
            continue;
        }
        ensure!(
            f.size() <= MAX_MEMBER,
            "CAMELS-BR metadata member too large"
        );
        let mut temp = tempfile::NamedTempFile::new_in(scratch)?;
        let n = std::io::copy(&mut (&mut f).take(MAX_MEMBER + 1), &mut temp)?;
        ensure!(n <= MAX_MEMBER, "CAMELS-BR metadata member too large");
        temp.flush()?;
        metadata(temp.path(), stations)?;
    }
    Ok(())
}
fn archive(
    r: &Request,
    path: &Path,
    stations: &Stations,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let mut z = zip::ZipArchive::new(File::open(path)?)?;
    for i in 0..z.len() {
        let f = z.by_index(i)?;
        let name = f.name().to_string();
        if f.is_dir() || !name.ends_with(".txt") {
            continue;
        }
        ensure!(f.size() <= MAX_MEMBER, "CAMELS-BR table member too large");
        table(r, &name, f.take(MAX_MEMBER + 1), stations, emit)?;
    }
    Ok(())
}
fn collect(path: &Path, files: &mut Vec<std::path::PathBuf>) -> Result<()> {
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            collect(&entry?.path(), files)?;
        }
    } else {
        files.push(path.to_owned());
    }
    Ok(())
}
pub(crate) fn import_file(
    r: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(r)?;
    let scratch = Path::new("runs");
    std::fs::create_dir_all(scratch)?;
    let directory_input = path.is_dir();
    let mut files = Vec::new();
    collect(path, &mut files)?;
    files.sort();
    let mut stations = Stations::new();
    for f in &files {
        match f.extension().and_then(|e| e.to_str()) {
            Some("gpkg") => metadata(f, &mut stations)?,
            Some("zip") => archive_metadata(
                &mut zip::ZipArchive::new(File::open(f)?)?,
                &mut stations,
                scratch,
            )?,
            _ => (),
        }
    }
    for f in files {
        match f.extension().and_then(|e| e.to_str()) {
            Some("zip") => archive(r, &f, &stations, emit)?,
            Some("txt") => {
                let recognized = table(r, &f.to_string_lossy(), File::open(&f)?, &stations, emit)?;
                ensure!(
                    recognized || directory_input,
                    "unrecognized CAMELS-BR time series file"
                );
            }
            Some("gpkg") => (),
            _ if directory_input => (),
            _ => bail!("unsupported CAMELS-BR input; use native TXT, ZIP or a directory"),
        }
    }
    Ok(Vec::new())
}
fn download(
    client: &reqwest::blocking::Client,
    base: &str,
    name: &str,
    directory: &Path,
) -> Result<std::path::PathBuf> {
    let response =
        crate::acquisition::common::http::send(client.get(format!("{base}/{name}.zip")))?;
    let target = directory.join(format!("{name}.zip"));
    crate::acquisition::common::http::install_archive(response, &target, MAX_ARCHIVE)?;
    Ok(target)
}
fn fetch_at(
    r: &Request,
    path: &Path,
    base: &str,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(r)?;
    std::fs::create_dir_all(path)?;
    let client = crate::acquisition::common::http::client(20, 1800, true)?;
    let location = download(&client, base, "13_CAMELS_BR_gauge_location", path)?;
    let mut stations = Stations::new();
    archive_metadata(
        &mut zip::ZipArchive::new(File::open(location)?)?,
        &mut stations,
        path,
    )?;
    for g in GROUPS {
        if !g.columns.iter().any(|(_, code)| wanted(r, code)) {
            continue;
        }
        let file = download(&client, base, g.name, path)?;
        archive(r, &file, &stations, emit)?;
    }
    Ok(Vec::new())
}
pub(crate) fn fetch(
    r: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    fetch_at(r, path, BASE, emit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{DateRange, Source};
    use std::io::Cursor;
    fn request() -> Request {
        Request::new(
            Source::CamelsBr,
            DateRange::new("1980-01-01".parse().unwrap(), "1980-01-03".parse().unwrap()).unwrap(),
        )
    }
    fn temp() -> tempfile::TempDir {
        std::fs::create_dir_all("runs").unwrap();
        tempfile::tempdir_in("runs").unwrap()
    }
    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap().into_inner()
    }
    const PRECIP: &[u8] =
        include_bytes!("../../../tests/fixtures/camels-br/10500000_precipitation.txt");
    const SIM: &[u8] =
        include_bytes!("../../../tests/fixtures/camels-br/10500000_simulated_streamflow.txt");
    fn gpkg(path: &Path) {
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("CREATE TABLE gpkg_contents(table_name TEXT); INSERT INTO gpkg_contents VALUES('location_gauges_streamflow'); CREATE TABLE location_gauges_streamflow(gauge_id REAL,gauge_name TEXT,gauge_lat REAL,gauge_lon REAL); INSERT INTO location_gauges_streamflow VALUES(10500000,'sample',-4.2347,-69.9447);").unwrap();
    }
    #[test]
    fn actual_release_fixtures_cover_every_measurement_group() -> Result<()> {
        let mut r = request();
        r.range.start = "1900-01-01".parse()?;
        r.range.end = "2025-12-31".parse()?;
        let mut products = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/camels-br"
        ))? {
            let file = entry?.path();
            if file.extension().and_then(|s| s.to_str()) != Some("txt") {
                continue;
            }
            table(
                &r,
                &file.to_string_lossy(),
                File::open(&file)?,
                &Stations::new(),
                &mut |b| {
                    assert_eq!(b.block.times.len(), 3);
                    products.insert(b.dataset.product);
                    Ok(())
                },
            )?;
        }
        assert_eq!(products.len(), GROUPS.len());
        Ok(())
    }
    #[test]
    fn native_precision_missing_and_filters() -> Result<()> {
        let mut r = request();
        r.variables = vec!["precipitation".into()];
        r.range.start = "1980-01-02".parse()?;
        let mut batches = Vec::new();
        table(
            &r,
            "10500000_precipitation.txt",
            PRECIP,
            &Stations::new(),
            &mut |b| {
                batches.push(b);
                Ok(())
            },
        )?;
        assert_eq!(batches.len(), 5);
        let by_source = |source: &str| {
            batches
                .iter()
                .find(|batch| batch.dataset.attributes["source_product"] == source)
                .unwrap()
        };
        assert_eq!(by_source("brdwgd").block.values, [None, None]);
        let cpc = by_source("cpc");
        assert_eq!(cpc.block.values, [Some(23.102), Some(0.022)]);
        assert_eq!(cpc.dataset.variable, "precipitation");
        assert_eq!(cpc.dataset.attributes["source_variable"], "p_cpc");
        assert_eq!(cpc.dataset.time_basis, TimeBasis::calendar_dates());
        assert_eq!(
            cpc.dataset.id,
            "camels-br/precipitation/10500000/precipitation/cpc"
        );
        r.stations = vec!["99999999".into()];
        table(
            &r,
            "10500000_precipitation.txt",
            PRECIP,
            &Stations::new(),
            &mut |_| panic!("station filter"),
        )?;
        Ok(())
    }
    #[test]
    fn all_published_schemas_and_product_identity() -> Result<()> {
        for g in GROUPS {
            let input = format!(
                "year month day {}\n1980 1 1 {}\n",
                g.columns
                    .iter()
                    .map(|(native, _)| *native)
                    .collect::<Vec<_>>()
                    .join(" "),
                vec!["-0.0123456789"; g.columns.len()].join(" ")
            );
            let mut batches = Vec::new();
            table(
                &request(),
                "10500000_native.txt",
                input.as_bytes(),
                &Stations::new(),
                &mut |b| {
                    batches.push(b);
                    Ok(())
                },
            )?;
            assert_eq!(batches.len(), g.columns.len());
            for b in batches {
                assert_eq!(b.block.values, vec![Some(-0.0123456789)]);
                assert!(
                    b.dataset
                        .id
                        .contains(&g.name.split_once("CAMELS_BR_").unwrap().1.replace('_', "-"))
                );
            }
        }
        Ok(())
    }
    #[test]
    fn bounded_batches_and_invalid_rows() -> Result<()> {
        let mut input = String::from("year month day simulated_streamflow_m3s\n");
        for n in 0..800 {
            let d = request().range.start + chrono::Duration::days(n);
            input.push_str(&format!("{} 1.23456789\n", d.format("%Y %m %d")));
        }
        let mut r = request();
        r.range.end = "1983-01-01".parse()?;
        let mut sizes = Vec::new();
        table(
            &r,
            "10500000_simulated_streamflow.txt",
            input.as_bytes(),
            &Stations::new(),
            &mut |b| {
                sizes.push(b.block.times.len());
                Ok(())
            },
        )?;
        assert_eq!(sizes, vec![366, 366, 68]);
        for rows in [
            "1980 1 1 inf\n",
            "1980 2 30 1\n",
            "1980 1 1 1\n1980 1 1 2\n",
            "1980 1 1\n",
        ] {
            let input = format!("year month day simulated_streamflow_m3s\n{rows}");
            assert!(
                table(
                    &r,
                    "10500000_simulated_streamflow.txt",
                    input.as_bytes(),
                    &Stations::new(),
                    &mut |_| Ok(())
                )
                .is_err()
            );
        }
        r.pressure_levels = vec![850];
        assert!(validate(&r).is_err());
        Ok(())
    }
    #[test]
    fn directory_and_zip_import_attach_native_metadata() -> Result<()> {
        let dir = temp();
        gpkg(&dir.path().join("location.gpkg"));
        std::fs::write(dir.path().join("CAMELS_BR_readme.txt"), "release readme")?;
        std::fs::write(
            dir.path().join("camels_br_topography.txt"),
            "excluded attributes",
        )?;
        std::fs::write(
            dir.path().join("description.xlsx"),
            "excluded attribute documentation",
        )?;
        std::fs::write(
            dir.path().join("series.zip"),
            zip(&[(
                "04_CAMELS_BR_streamflow_simulated/10500000_simulated_streamflow.txt",
                SIM,
            )]),
        )?;
        let mut batches = Vec::new();
        import_file(&request(), dir.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })?;
        let station = batches[0].dataset.station.as_ref().unwrap();
        assert_eq!(station.name.as_deref(), Some("sample"));
        assert_eq!(station.latitude, Some(-4.2347));
        assert_eq!(batches[0].block.values[0], Some(2280.9443));
        Ok(())
    }
    #[test]
    fn dispatch_stores_native_dates_and_shared_station_metadata() -> Result<()> {
        let dir = temp();
        let inputs = dir.path().join("inputs");
        std::fs::create_dir(&inputs)?;
        gpkg(&inputs.join("location.gpkg"));
        std::fs::write(inputs.join("10500000_simulated_streamflow.txt"), SIM)?;
        std::fs::write(inputs.join("10500000_precipitation.txt"), PRECIP)?;
        let mut collection = crate::store::Collection::create(dir.path().join("collection"))?;
        let report = crate::acquisition::import_file(&mut collection, &request(), &inputs)?;
        assert_eq!(report.batches, 6);
        assert_eq!(report.samples, 18);
        for id in [
            "camels-br/streamflow-simulated/10500000/discharge_simulated",
            "camels-br/precipitation/10500000/precipitation/cpc",
        ] {
            let dataset = collection.dataset(id)?;
            assert_eq!(dataset.station.unwrap().name.as_deref(), Some("sample"));
            let block = collection.read(id, &crate::store::Selection::default())?;
            assert_eq!(block.times, ["1980-01-01", "1980-01-02", "1980-01-03"]);
        }
        Ok(())
    }
    #[test]
    fn mock_fetch_downloads_selected_archive_and_metadata() -> Result<()> {
        use crate::acquisition::common::http::test_support::{response, server};
        let dir = temp();
        gpkg(&dir.path().join("location.gpkg"));
        let locations = zip(&[(
            "13_CAMELS_BR_gauge_location/location_gauges_streamflow.gpkg",
            &std::fs::read(dir.path().join("location.gpkg"))?,
        )]);
        let series = zip(&[(
            "04_CAMELS_BR_streamflow_simulated/10500000_simulated_streamflow.txt",
            SIM,
        )]);
        let (url, worker) = server(vec![
            response("200 OK", &[], &locations),
            response("200 OK", &[], &series),
        ]);
        let mut r = request();
        r.variables = vec!["discharge_simulated".into()];
        let mut batches = Vec::new();
        fetch_at(&r, dir.path(), &url, &mut |b| {
            batches.push(b);
            Ok(())
        })?;
        assert_eq!(batches.len(), 1);
        assert_eq!(
            batches[0].dataset.station.as_ref().unwrap().longitude,
            Some(-69.9447)
        );
        let calls = worker.join().unwrap();
        assert!(calls[0][0].contains("13_CAMELS_BR_gauge_location.zip"));
        assert!(calls[1][0].contains("04_CAMELS_BR_streamflow_simulated.zip"));
        Ok(())
    }
}

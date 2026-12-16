//! CABra version 5 native daily tables, without measurement transformations.
use crate::acquisition::{Batch, Request, SeriesBuilder};
use crate::store::{Station, TimeBasis};
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

const BASE: &str = "https://zenodo.org/api/records/7612350/files";
const CHUNK: usize = 366;
const MAX_MEMBER: u64 = 8 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 1024 * 1024 * 1024;
const STREAMFLOW: &[(&str, &str)] = &[("Streamflow", "discharge"), ("Quality", "quality_flag")];
const CLIMATE: &[(&str, &str)] = &[
    ("p", "precipitation"),
    ("tmin", "temperature_air_min"),
    ("tmax", "temperature_air_max"),
    ("rh", "humidity_relative"),
    ("wnd", "wind_speed"),
    ("srad", "radiation_solar_surface_downward"),
    ("et", "evapotranspiration_actual"),
    ("pet_pm", "evapotranspiration_potential_penman_monteith"),
    ("pet_pt", "evapotranspiration_potential_priestley_taylor"),
    ("pet_hg", "evapotranspiration_potential_hargreaves"),
];
type Stations = BTreeMap<String, Station>;

pub(crate) fn validate(r: &Request) -> Result<()> {
    r.reject_source_timezone()?;
    ensure!(r.pressure_levels.is_empty(), "CABra has no pressure levels");
    ensure!(
        r.cycle.is_none() && r.bbox.is_none(),
        "CABra accepts station selection, not cycle or bbox"
    );
    r.variables(
        &STREAMFLOW
            .iter()
            .chain(CLIMATE)
            .map(|(_, code)| *code)
            .collect::<Vec<_>>(),
    )
}
fn wanted(r: &Request, v: &str) -> bool {
    r.variables.is_empty() || r.variables.iter().any(|x| x == v)
}
fn identity(name: &str) -> Option<(&str, &str)> {
    let file = Path::new(name)
        .file_name()?
        .to_str()?
        .strip_prefix("CABra_")?
        .strip_suffix(".txt")?;
    let (id, suffix) = file.split_once('_')?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let product = match suffix {
        "streamflow" => "streamflow",
        "climate_ENS" => "climate-ens",
        "climate_ERA5" => "climate-era5",
        "climate_REF" => "climate-ref",
        _ => return None,
    };
    Some((id, product))
}
fn builder(
    product: &str,
    station: &Station,
    v: &str,
    native: &str,
    units: &str,
    attrs: &BTreeMap<String, String>,
) -> SeriesBuilder {
    let mut b = SeriesBuilder::new(
        &format!("cabra/{product}/{}/{v}", station.code),
        "cabra",
        product,
        &station.code,
        v,
        if units.is_empty() { "1" } else { units },
        "as_published",
        TimeBasis::CalendarDate {
            observation_day: None,
        },
    );
    b.dataset.station = Some(station.clone());
    b.dataset.attributes.clone_from(attrs);
    b.dataset
        .attributes
        .insert("source_variable".into(), native.into());
    b = b.with_cadence(86_400);
    if units.is_empty() {
        b.dataset
            .attributes
            .insert("native_units".into(), String::new());
    }
    b
}
fn table(
    r: &Request,
    name: &str,
    input: impl Read,
    stations: &Stations,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<(bool, Option<String>)> {
    let Some((id, product)) = identity(name) else {
        return Ok((false, None));
    };
    if !r.stations.is_empty() && !r.stations.iter().any(|s| s == id) {
        return Ok((true, None));
    }
    let mut station = stations
        .get(id)
        .cloned()
        .unwrap_or_else(|| Station::new("cabra", id));
    let mut attrs = BTreeMap::new();
    let mut lines = BufReader::new(input).lines();
    let mut columns = Vec::new();
    let mut station_header = false;
    let mut description = Vec::new();
    for line in lines.by_ref().take(40) {
        let line = line?;
        if line.split_whitespace().take(3).eq(["Year", "Month", "Day"]) {
            columns = line.split('\t').map(|s| s.trim().to_owned()).collect();
            break;
        }
        let parts: Vec<_> = line.split('\t').map(str::trim).collect();
        match parts.first().copied().unwrap_or("") {
            "CABra ID" => {
                ensure!(
                    parts.get(1).copied() == Some(id),
                    "CABra filename and header station differ"
                );
                station_header = true;
            }
            "ANA ID" => {
                attrs.insert(
                    "ana_id".into(),
                    parts.get(1).context("missing ANA ID")?.to_string(),
                );
            }
            "Longitude" => {
                station.longitude = Some(parts.get(1).context("missing longitude")?.parse()?)
            }
            "Latitude" => {
                station.latitude = Some(parts.get(1).context("missing latitude")?.parse()?)
            }
            "Elevation" => {
                let value = parts.get(1).context("missing native elevation")?;
                ensure!(
                    value.parse::<f64>()?.is_finite(),
                    "invalid native elevation"
                );
                attrs.insert(
                    "native_header_elevation".into(),
                    format!("{value} {}", parts.get(2).copied().unwrap_or("")),
                );
            }
            "Area" => (),
            _ if !line.trim().is_empty() => description.push(line.trim().to_owned()),
            _ => (),
        }
    }
    ensure!(station_header, "missing CABra station ID");
    if columns.is_empty() && product == "climate-ref" && description.iter().any(|s| s == "This catchment is not totally covered by the Xavier et al. (2016) dataset, please use ERA5 or ENS data") {
        return Ok((true, Some(format!("CABra {id}: REF data unpublished because catchment is not totally covered by the Xavier dataset"))));
    }
    ensure!(!columns.is_empty(), "missing CABra daily table header");
    ensure!(attrs.contains_key("ana_id"), "missing CABra ANA ID");
    ensure!(
        station
            .latitude
            .is_some_and(|v| v.is_finite() && (-90.0..=90.0).contains(&v))
            && station
                .longitude
                .is_some_and(|v| v.is_finite() && (-180.0..=180.0).contains(&v)),
        "invalid CABra station coordinates/elevation"
    );
    let (variables, suffix) = if product == "streamflow" {
        (STREAMFLOW, None)
    } else {
        (CLIMATE, product.strip_prefix("climate-"))
    };
    ensure!(
        columns.len() == variables.len() + 3
            && columns[3..]
                .iter()
                .zip(variables)
                .all(|(column, (native, _))| {
                    match suffix {
                        Some(suffix) if !native.starts_with("pet_") => {
                            *column == format!("{native}_{suffix}")
                        }
                        _ => column == native,
                    }
                }),
        "unsupported CABra table schema"
    );
    let unit_line = lines.next().context("missing CABra units row")??;
    let units: Vec<_> = unit_line.split('\t').map(str::trim).collect();
    ensure!(
        units.len() == columns.len(),
        "CABra units row width differs from header"
    );
    ensure!(
        units
            .iter()
            .enumerate()
            .skip(3)
            .all(|(i, u)| !u.is_empty() || columns[i] == "Quality"),
        "missing CABra measurement unit"
    );
    attrs.insert("source_description".into(), description.join("\n"));
    let selected: Vec<_> = variables
        .iter()
        .enumerate()
        .map(|(i, (_, code))| (i + 3, *code))
        .filter(|(_, code)| wanted(r, code))
        .collect();
    let make =
        |i: usize, code: &str| builder(product, &station, code, &columns[i], units[i], &attrs);
    let mut builders: Vec<_> = selected.iter().map(|(i, code)| make(*i, code)).collect();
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
            "CABra row width differs from header"
        );
        let date =
            NaiveDate::from_ymd_opt(fields[0].parse()?, fields[1].parse()?, fields[2].parse()?)
                .context("invalid CABra date")?;
        ensure!(
            previous.is_none_or(|p| p < date),
            "CABra dates must be strictly increasing"
        );
        previous = Some(date);
        if !r.range.contains(date) {
            continue;
        }
        for ((i, _), b) in selected.iter().zip(&mut builders) {
            let value = if fields[*i].eq_ignore_ascii_case("nan") {
                None
            } else {
                Some(
                    fields[*i]
                        .parse::<f64>()
                        .context("invalid CABra measurement")?,
                )
            };
            b.push(&date.to_string(), value)?;
        }
        count += 1;
        if count == CHUNK {
            for ((i, v), b) in selected.iter().zip(&mut builders) {
                emit(std::mem::replace(b, make(*i, v)).finish()?)?;
            }
            count = 0;
        }
    }
    for b in builders {
        if !b.is_empty() {
            emit(b.finish()?)?;
        }
    }
    Ok((true, None))
}
fn metadata(input: impl Read, stations: &mut Stations) -> Result<()> {
    // Only outlet location/administrative fields and gauge elevation.
    let mut lines = BufReader::new(input).split(b'\n');
    let mut columns = Vec::new();
    for line in lines.by_ref() {
        let line = line?;
        if line.windows(b"CABra ID".len()).any(|v| v == b"CABra ID") {
            columns = String::from_utf8(line)?
                .split('\t')
                .map(|s| s.trim().to_owned())
                .collect();
            break;
        }
    }
    ensure!(!columns.is_empty(), "missing CABra metadata header");
    lines.next().context("missing metadata units")??;
    let general = columns.iter().any(|v| v == "gauge_hreg");
    let elevation = columns.iter().position(|v| v == "elev_gauge");
    ensure!(
        general || elevation.is_some(),
        "unsupported CABra station metadata table"
    );
    for line in lines {
        let line = line?;
        let (text, _, _) = encoding_rs::WINDOWS_1252.decode(&line);
        if text.trim().is_empty() {
            continue;
        }
        let f: Vec<_> = text.split('\t').map(str::trim).collect();
        ensure!(f.len() == columns.len(), "invalid CABra metadata row");
        let s = stations
            .entry(f[0].into())
            .or_insert_with(|| Station::new("cabra", f[0]));
        if general {
            s.longitude = Some(f[2].parse()?);
            s.latitude = Some(f[3].parse()?);
            s.region = Some(f[4].into());
            s.uf = Some(f[6].into());
        }
        if let Some(i) = elevation {
            let v: f64 = f[i].parse()?;
            ensure!(v.is_finite(), "invalid CABra gauge elevation");
            s.elevation_m = Some(v);
        }
    }
    Ok(())
}
fn metadata_file(name: &Path) -> bool {
    name.file_name().is_some_and(|n| {
        n == "CABra_general_attributes.txt" || n == "CABra_topography_attributes.txt"
    })
}

fn archive_metadata(path: &Path, stations: &mut Stations) -> Result<()> {
    let mut z = zip::ZipArchive::new(File::open(path)?)?;
    for i in 0..z.len() {
        let f = z.by_index(i)?;
        if metadata_file(Path::new(f.name())) {
            ensure!(f.size() <= MAX_MEMBER, "CABra metadata too large");
            metadata(f.take(MAX_MEMBER + 1), stations)?;
        }
    }
    Ok(())
}
fn archive(
    r: &Request,
    path: &Path,
    stations: &Stations,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let mut z = zip::ZipArchive::new(File::open(path)?)?;
    for i in 0..z.len() {
        let f = z.by_index(i)?;
        let name = f.name().to_owned();
        if identity(&name).is_some() {
            ensure!(f.size() <= MAX_MEMBER, "CABra member too large");
            if let (_, Some(warning)) = table(r, &name, f.take(MAX_MEMBER + 1), stations, emit)? {
                warnings.push(warning);
            }
        }
    }
    Ok(warnings)
}
fn collect(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_dir() {
        for e in std::fs::read_dir(path)? {
            let e = e?;
            if !e.file_type()?.is_symlink() {
                collect(&e.path(), files)?;
            }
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
    let mut files = Vec::new();
    collect(path, &mut files)?;
    files.sort();
    let mut stations = Stations::new();
    let mut warnings = Vec::new();
    for f in &files {
        if f.extension().is_some_and(|e| e == "zip") {
            archive_metadata(f, &mut stations)?;
        } else if metadata_file(f) {
            metadata(File::open(f)?, &mut stations)?;
        }
    }
    for f in files {
        match f.extension().and_then(|v| v.to_str()) {
            Some("zip") => warnings.extend(archive(r, &f, &stations, emit)?),
            Some("txt") => {
                let (recognized, warning) =
                    table(r, &f.to_string_lossy(), File::open(&f)?, &stations, emit)?;
                warnings.extend(warning);
                ensure!(
                    recognized || path.is_dir(),
                    "unrecognized CABra time series file"
                );
            }
            _ if path.is_dir() => (),
            _ => bail!("unsupported CABra input; use native TXT, ZIP or a directory"),
        }
    }
    Ok(warnings)
}
fn download(
    client: &reqwest::blocking::Client,
    base: &str,
    name: &str,
    path: &Path,
) -> Result<tempfile::NamedTempFile> {
    let response =
        crate::acquisition::common::http::send(client.get(format!("{base}/{name}/content")))?;
    let mut file = tempfile::NamedTempFile::new_in(path)?;
    let size = std::io::copy(&mut response.take(MAX_ARCHIVE + 1), &mut file)?;
    ensure!(size <= MAX_ARCHIVE, "CABra archive too large");
    file.flush()?;
    Ok(file)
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
    let meta = download(&client, base, "CABra_attributes.zip", path)?;
    let mut stations = Stations::new();
    let mut warnings = Vec::new();
    archive_metadata(meta.path(), &mut stations)?;
    for (name, needed) in [
        (
            "CABra_streamflow_daily_series.zip",
            r.variables.is_empty()
                || r.variables
                    .iter()
                    .any(|v| STREAMFLOW.iter().any(|(_, code)| code == v)),
        ),
        (
            "CABra_climate_daily_series.zip",
            r.variables.is_empty()
                || r.variables
                    .iter()
                    .any(|v| !STREAMFLOW.iter().any(|(_, code)| code == v)),
        ),
    ] {
        if needed {
            let file = download(&client, base, name, path)?;
            warnings.extend(archive(r, file.path(), &stations, emit)?);
        }
    }
    Ok(warnings)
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
            Source::Cabra,
            DateRange::new(
                NaiveDate::from_ymd_opt(1980, 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(2010, 12, 31).unwrap(),
            )
            .unwrap(),
        )
    }
    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cabra")
    }
    fn scratch() -> tempfile::TempDir {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&p).unwrap();
        tempfile::tempdir_in(p).unwrap()
    }
    fn zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            z.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }
    #[test]
    fn all_native_products_keep_columns_units_and_outlet_metadata() {
        let mut batches = Vec::new();
        import_file(&request(), &fixtures(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches.len(), 34);
        let b = batches
            .iter()
            .find(|b| b.dataset.id == "cabra/climate-era5/100/precipitation")
            .unwrap();
        assert_eq!(b.block.values[0], Some(2.451));
        assert_eq!(b.dataset.units, "mm");
        assert_eq!(b.block.times[0], "1980-01-01");
        let s = b.dataset.station.as_ref().unwrap();
        assert_eq!(s.longitude, Some(-45.982));
        assert_eq!(s.latitude, Some(-5.767));
        assert_eq!(s.elevation_m, Some(161.8));
        assert_eq!(s.uf.as_deref(), Some("MA"));
        assert_eq!(b.dataset.attributes["ana_id"], "33205000");
        assert_eq!(
            b.dataset.time_basis,
            TimeBasis::CalendarDate {
                observation_day: None
            }
        );
        let temp = batches
            .iter()
            .find(|b| b.dataset.variable == "temperature_air_min")
            .unwrap();
        assert_eq!(temp.dataset.units, "°C");
        assert_eq!(
            batches
                .iter()
                .find(|b| b.dataset.variable == "wind_speed")
                .unwrap()
                .dataset
                .units,
            "m s¯¹"
        );
        assert_eq!(
            batches
                .iter()
                .find(|b| b.dataset.variable == "radiation_solar_surface_downward")
                .unwrap()
                .dataset
                .units,
            "MJ m¯²"
        );
        let pet: Vec<_> = batches
            .iter()
            .filter(|b| b.dataset.variable == "evapotranspiration_potential_penman_monteith")
            .collect();
        assert_eq!(pet.len(), 3);
        assert_ne!(pet[0].dataset.id, pet[1].dataset.id);
        let flow = batches
            .iter()
            .find(|b| b.dataset.id == "cabra/streamflow/106/discharge")
            .unwrap();
        assert_eq!(flow.dataset.units, "(m³s¯¹)");
        assert_eq!(flow.block.values[31], None);
        let quality = batches
            .iter()
            .find(|b| b.dataset.id == "cabra/streamflow/106/quality_flag")
            .unwrap();
        assert_eq!(quality.block.values[31], Some(2.0)); // No QC applied to values.
    }
    #[test]
    fn filters_and_missing_signs_zeroes_are_not_transformations() {
        let raw = std::fs::read_to_string(fixtures().join("CABra_100_climate_REF.txt")).unwrap();
        let header = raw
            .lines()
            .position(|l| l.trim_start().starts_with("Year"))
            .unwrap();
        let mut lines: Vec<String> = raw.lines().take(header + 2).map(str::to_owned).collect();
        for (day, value) in [(1, "0.000"), (2, "-1.23456789"), (3, "NaN"), (4, "0.001")] {
            lines.push(format!(
                "1980\t1\t{day}\t{value}\t-2.5\t30\t80\t1\t20\t3\t4\t5\t6"
            ));
        }
        let mut r = request();
        r.variables = vec!["precipitation".into()];
        r.stations = vec!["100".into()];
        r.range.end = NaiveDate::from_ymd_opt(1980, 1, 3).unwrap();
        let mut b = Vec::new();
        table(
            &r,
            "CABra_100_climate_REF.txt",
            lines.join("\n").as_bytes(),
            &Stations::new(),
            &mut |v| {
                b.push(v);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].block.values, vec![Some(0.0), Some(-1.23456789), None]);
        r.stations = vec!["101".into()];
        table(
            &r,
            "CABra_100_climate_REF.txt",
            raw.as_bytes(),
            &Stations::new(),
            &mut |_| panic!("unselected station emitted"),
        )
        .unwrap();
    }
    #[test]
    fn zip_import_and_fetch_use_native_archives() {
        use crate::acquisition::common::http::test_support::{response, server};
        let flow = std::fs::read(fixtures().join("CABra_100_streamflow.txt")).unwrap();
        let metadata = std::fs::read(fixtures().join("CABra_general_attributes.txt")).unwrap();
        let flowzip = zip(&[("CABra_daily_streamflow/CABra_100_streamflow.txt", flow)]);
        let metazip = zip(&[("CABra_attributes/CABra_general_attributes.txt", metadata)]);
        let (url, worker) = server(vec![
            response("200 OK", &[], &metazip),
            response("200 OK", &[], &flowzip),
        ]);
        let dir = scratch();
        let mut r = request();
        r.variables = vec!["discharge".into()];
        let mut b = Vec::new();
        fetch_at(&r, dir.path(), &url, &mut |v| {
            b.push(v);
            Ok(())
        })
        .unwrap();
        let requests = worker.join().unwrap();
        assert!(requests[0][0].contains("/CABra_attributes.zip/content"));
        assert!(requests[1][0].contains("/CABra_streamflow_daily_series.zip/content"));
        assert_eq!(b.len(), 1);
        assert_eq!(
            b[0].dataset.station.as_ref().unwrap().uf.as_deref(),
            Some("MA")
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let archive = dir.path().join("native.zip");
        std::fs::write(&archive, flowzip).unwrap();
        let mut local = Vec::new();
        import_file(&r, &archive, &mut |v| {
            local.push(v);
            Ok(())
        })
        .unwrap();
        assert_eq!(local[0].block, b[0].block);
    }
    #[test]
    fn published_ref_unavailability_is_reported_and_store_round_trip_works() {
        let mut r = request();
        r.stations = vec!["1".into()];
        let warnings = import_file(&r, &fixtures().join("CABra_1_climate_REF.txt"), &mut |_| {
            panic!("no REF series is published")
        })
        .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("not totally covered"));
        r.stations = vec!["106".into()];
        let dir = scratch();
        let mut collection =
            crate::store::Collection::create(dir.path().join("collection")).unwrap();
        let report = crate::acquisition::import_file(&mut collection, &r, &fixtures()).unwrap();
        assert_eq!(report.batches, 2);
        let list = collection.list().unwrap();
        assert_eq!(list.len(), 2);
        assert!(
            list.iter()
                .all(|e| e.dataset.station.as_ref().unwrap().uf.as_deref() == Some("MA"))
        );
        let quality = list
            .iter()
            .find(|e| e.dataset.variable == "quality_flag")
            .unwrap();
        assert_eq!(quality.dataset.units, "1");
        assert_eq!(quality.dataset.attributes["native_units"], "");
        let mut csv = Vec::new();
        collection
            .export_csv(
                "cabra/streamflow/106/discharge",
                &crate::store::Selection::default(),
                &mut csv,
            )
            .unwrap();
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("1980-11-01"));
    }
    #[test]
    fn failed_http_does_not_leave_partial_archives() {
        use crate::acquisition::common::http::test_support::{response, server};
        let (url, worker) = server(vec![response(
            "503 Service Unavailable",
            &[],
            b"unavailable",
        )]);
        let dir = scratch();
        assert!(fetch_at(&request(), dir.path(), &url, &mut |_| Ok(())).is_err());
        worker.join().unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    #[test]
    fn bounded_batches_and_invalid_native_rows() {
        let raw = std::fs::read_to_string(fixtures().join("CABra_100_streamflow.txt")).unwrap();
        let header = raw
            .lines()
            .position(|l| l.trim_start().starts_with("Year"))
            .unwrap();
        let preamble = raw.lines().take(header + 2).collect::<Vec<_>>().join("\n");
        let mut long = preamble.clone();
        for i in 0..800 {
            let date = NaiveDate::from_ymd_opt(1980, 1, 1).unwrap() + chrono::Duration::days(i);
            use chrono::Datelike;
            long.push_str(&format!(
                "\n{}\t{}\t{}\t0\t0",
                date.year(),
                date.month(),
                date.day()
            ));
        }
        let mut n = Vec::new();
        table(
            &request(),
            "CABra_100_streamflow.txt",
            long.as_bytes(),
            &Stations::new(),
            &mut |b| {
                n.push(b.block.times.len());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(n, vec![366, 366, 366, 366, 68, 68]);
        for tail in [
            "\n1980 2 30 1 2",
            "\n1980 1 1 1 2\n1980 1 1 1 2",
            "\n1980 1 1 inf 2",
            "\n1980 1 1 1",
        ] {
            assert!(
                table(
                    &request(),
                    "CABra_100_streamflow.txt",
                    format!("{preamble}{tail}").as_bytes(),
                    &Stations::new(),
                    &mut |_| Ok(())
                )
                .is_err()
            );
        }
        let mut r = request();
        r.pressure_levels = vec![850];
        assert!(validate(&r).is_err());
        r.pressure_levels.clear();
        r.variables = vec!["rain".into()];
        assert!(validate(&r).is_err());
    }
}

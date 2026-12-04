//! Original UNIPLU-BR v1.0 state/year ZIP and Parquet tables.
use crate::acquisition::options::StationOption;
pub(crate) const STATION_OPTIONS: &[StationOption] = &[
    StationOption::State,
    StationOption::Cadence,
    StationOption::Network,
];
use crate::acquisition::{Batch, Request, SeriesBuilder};
use crate::store::{Dataset, TimeBasis, Timezone};
use anyhow::{Context, Result, bail, ensure};
use arrow_array::{
    Array, Date32Array, Date64Array, Float64Array, Int64Array, LargeStringArray, RecordBatch,
    RecordBatchReader, StringArray, TimestampMicrosecondArray, TimestampMillisecondArray,
    TimestampNanosecondArray, TimestampSecondArray,
};
use arrow_schema::{DataType, TimeUnit};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
};

const URL: &str = "https://zenodo.org/records/18883358/files/Brazilian%20Unified%20Rainfall%20Dataset%20%281885%20-%202025%29.zip?download=1";
const CHUNK: usize = 4096;
const MAX_MEMBER: u64 = 4 * 1024 * 1024 * 1024;

pub(crate) fn validate(r: &Request) -> Result<()> {
    r.reject_source_timezone()?;
    r.variables(&["rain_mm"])?;
    ensure!(
        r.bbox.is_none() && r.cycle.is_none() && r.pressure_levels.is_empty(),
        "UNIPLU-BR accepts stations and dates, not bbox, cycle or pressure levels"
    );
    Ok(())
}
fn text(b: &RecordBatch, name: &str, i: usize) -> Result<String> {
    let a = b
        .column_by_name(name)
        .with_context(|| format!("missing {name}"))?;
    ensure!(!a.is_null(i), "null {name}");
    if let Some(a) = a.as_any().downcast_ref::<StringArray>() {
        return Ok(a.value(i).into());
    }
    if let Some(a) = a.as_any().downcast_ref::<LargeStringArray>() {
        return Ok(a.value(i).into());
    }
    bail!("{name} must be a string")
}
fn optional_text(b: &RecordBatch, name: &str, i: usize) -> Result<Option<String>> {
    let a = b
        .column_by_name(name)
        .with_context(|| format!("missing {name}"))?;
    if a.is_null(i) {
        Ok(None)
    } else {
        text(b, name, i).map(Some)
    }
}
fn number(b: &RecordBatch, name: &str, i: usize) -> Result<Option<f64>> {
    let a = b
        .column_by_name(name)
        .with_context(|| format!("missing {name}"))?;
    if a.is_null(i) {
        return Ok(None);
    }
    let v = if let Some(a) = a.as_any().downcast_ref::<Float64Array>() {
        a.value(i)
    } else if let Some(a) = a.as_any().downcast_ref::<Int64Array>() {
        a.value(i) as f64
    } else {
        bail!("{name} must be numeric");
    };
    ensure!(!v.is_infinite(), "infinite {name}");
    Ok((!v.is_nan()).then_some(v))
}
fn batches(path: &Path) -> Result<parquet::arrow::arrow_reader::ParquetRecordBatchReader> {
    Ok(ParquetRecordBatchReaderBuilder::try_new(File::open(path)?)?
        .with_batch_size(CHUNK)
        .build()?)
}
// Keep source labels readable. Escape only ID/product delimiters and traversal
// components; the store handles filesystem escaping independently.
fn component(s: &str) -> String {
    if s == "." || s == ".." {
        return s.replace('.', "%2E");
    }
    s.chars()
        .map(|c| match c {
            '%' => "%25".into(),
            '/' => "%2F".into(),
            ';' => "%3B".into(),
            '=' => "%3D".into(),
            c => c.to_string(),
        })
        .collect()
}
#[derive(Debug)]
struct Gauge {
    dataset: Dataset,
    utc: Option<i32>,
}
fn metadata(r: &Request, path: &Path, datetime_type: &DataType) -> Result<BTreeMap<String, Gauge>> {
    let mut gauges = BTreeMap::<String, Gauge>::new();
    for batch in batches(path)? {
        let b = batch?;
        for i in 0..b.num_rows() {
            let code = text(&b, "gauge_code", i)?;
            if !r.stations.is_empty() && !r.stations.contains(&code) {
                continue;
            }
            let network = text(&b, "network", i)?;
            let cadence = text(&b, "time_step", i)?;
            // UTC is ancillary for embedded-zone timestamps and calendar dates.
            // Only a naive timestamp requires a valid station declaration.
            let utc_hours = number(&b, "UTC", i)
                .ok()
                .flatten()
                .filter(|utc| utc.fract() == 0.0 && (-23.0..=23.0).contains(utc));
            let utc = utc_hours.map(|hours| (hours * 3600.0) as i32);
            let basis = match datetime_type {
                DataType::Timestamp(_, None) => TimeBasis::LocalDateTime {
                    timezone: Timezone::FixedOffset(
                        utc.context("missing or invalid UTC offset for naive datetime")?,
                    ),
                },
                DataType::Timestamp(_, Some(_)) => TimeBasis::OffsetTimestamps,
                DataType::Date32 | DataType::Date64 => TimeBasis::calendar_dates(),
                other => bail!("unsupported datetime type {other:?}"),
            };
            let mut product = format!(
                "network={};cadence={}",
                component(&network),
                component(&cadence)
            );
            if let TimeBasis::LocalDateTime {
                timezone: Timezone::FixedOffset(seconds),
            } = &basis
            {
                product.push_str(&format!(";utc={seconds}"));
            }
            let mut builder = SeriesBuilder::new(
                &format!("uniplu-br/{product}/{}/rain_mm", component(&code)),
                "uniplu-br",
                &product,
                &code,
                "rain_mm",
                "mm",
                "as_published",
                basis,
            );
            let s = builder.dataset.station.as_mut().unwrap();
            s.municipality = optional_text(&b, "city", i)?;
            s.uf = optional_text(&b, "state", i)?;
            s.latitude = number(&b, "lat", i)?;
            s.longitude = number(&b, "long", i)?;
            s.elevation_m = number(&b, "elevation", i)?;
            for (name, value) in [("network", network), ("time_step", cadence)] {
                builder.dataset.attributes.insert(name.into(), value);
            }
            if let Some(hours) = utc_hours {
                builder
                    .dataset
                    .attributes
                    .insert("UTC".into(), hours.to_string());
            }
            if let Some(value) = optional_text(&b, "responsible", i)? {
                builder
                    .dataset
                    .attributes
                    .insert("responsible".into(), value);
            }
            let gauge = Gauge {
                dataset: builder.dataset,
                utc,
            };
            if let Some(old) = gauges.get(&code) {
                ensure!(
                    old.dataset == gauge.dataset,
                    "ambiguous metadata for gauge {code}: data table has no network discriminator"
                );
            }
            gauges.insert(code, gauge);
        }
    }
    Ok(gauges)
}
fn time(b: &RecordBatch, i: usize, utc: Option<i32>) -> Result<(String, TimeBasis, NaiveDate)> {
    let a = b.column_by_name("datetime").context("missing datetime")?;
    ensure!(!a.is_null(i), "null datetime");
    let (seconds, nanos, precision, zone) = match a.data_type() {
        DataType::Timestamp(unit, zone) => {
            let (v, factor, precision) = match unit {
                TimeUnit::Nanosecond => (
                    a.as_any()
                        .downcast_ref::<TimestampNanosecondArray>()
                        .unwrap()
                        .value(i),
                    1_000_000_000,
                    9,
                ),
                TimeUnit::Microsecond => (
                    a.as_any()
                        .downcast_ref::<TimestampMicrosecondArray>()
                        .unwrap()
                        .value(i),
                    1_000_000,
                    6,
                ),
                TimeUnit::Millisecond => (
                    a.as_any()
                        .downcast_ref::<TimestampMillisecondArray>()
                        .unwrap()
                        .value(i),
                    1000,
                    3,
                ),
                TimeUnit::Second => (
                    a.as_any()
                        .downcast_ref::<TimestampSecondArray>()
                        .unwrap()
                        .value(i),
                    1,
                    0,
                ),
            };
            (
                v.div_euclid(factor),
                (v.rem_euclid(factor) * (1_000_000_000 / factor)) as u32,
                precision,
                zone,
            )
        }
        DataType::Date32 => {
            let date = NaiveDate::from_ymd_opt(1970, 1, 1)
                .unwrap()
                .checked_add_signed(chrono::Duration::days(i64::from(
                    a.as_any().downcast_ref::<Date32Array>().unwrap().value(i),
                )))
                .context("date outside range")?;
            return Ok((date.to_string(), TimeBasis::calendar_dates(), date));
        }
        DataType::Date64 => {
            let v = a.as_any().downcast_ref::<Date64Array>().unwrap().value(i);
            ensure!(
                v.rem_euclid(86_400_000) == 0,
                "Date64 is not a calendar date"
            );
            let date = DateTime::<Utc>::from_timestamp_millis(v)
                .context("date outside range")?
                .date_naive();
            return Ok((date.to_string(), TimeBasis::calendar_dates(), date));
        }
        other => bail!("unsupported datetime type {other:?}"),
    };
    let clock =
        DateTime::<Utc>::from_timestamp(seconds, nanos).context("datetime outside range")?;
    if let Some(zone) = zone {
        let zone: Timezone = zone
            .parse()
            .context("unsupported embedded Parquet timezone")?;
        let clock = match zone {
            Timezone::FixedOffset(seconds) => clock.with_timezone(
                &chrono::FixedOffset::east_opt(seconds).context("invalid embedded offset")?,
            ),
            Timezone::Iana(zone) => clock.with_timezone(&zone).fixed_offset(),
        };
        ensure!(
            clock.offset().local_minus_utc().rem_euclid(60) == 0,
            "embedded Parquet timezone has a historical offset with seconds; cannot represent it without changing the instant"
        );
        let mut label = clock.format("%Y-%m-%dT%H:%M:%S").to_string();
        if precision > 0 {
            label.push_str(&format!(".{:09}", nanos)[..precision + 1]);
        }
        label.push_str(&clock.format("%:z").to_string());
        return Ok((label, TimeBasis::OffsetTimestamps, clock.date_naive()));
    }
    let naive = TimeBasis::LocalDateTime {
        timezone: Timezone::FixedOffset(
            utc.context("missing or invalid UTC offset for naive datetime")?,
        ),
    };
    let mut label = clock.format("%Y-%m-%dT%H:%M:%S").to_string();
    if precision > 0 {
        label.push_str(&format!(".{:09}", nanos)[..precision + 1]);
    }
    Ok((label, naive, clock.date_naive()))
}
fn tables(
    r: &Request,
    info: &Path,
    data: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let reader = batches(data)?;
    let schema = reader.schema();
    let datetime_type = schema
        .field_with_name("datetime")
        .context("missing datetime")?
        .data_type();
    let gauges = metadata(r, info, datetime_type)?;
    for batch in reader {
        let b = batch?;
        let mut builders = BTreeMap::<String, SeriesBuilder>::new();
        for i in 0..b.num_rows() {
            let code = text(&b, "gauge_code", i)?;
            if !r.stations.is_empty() && !r.stations.contains(&code) {
                continue;
            }
            let gauge = gauges
                .get(&code)
                .with_context(|| format!("no metadata for {code}"))?;
            let (label, basis, date) = time(&b, i, gauge.utc)?;
            if !r.range.contains(date) {
                continue;
            }
            let key = format!("{}-{}", code, basis.kind());
            let builder = builders.entry(key).or_insert_with(|| {
                let mut builder = SeriesBuilder::new(
                    "unused",
                    "uniplu-br",
                    "unused",
                    &code,
                    "rain_mm",
                    "mm",
                    "as_published",
                    basis.clone(),
                );
                builder.dataset = gauge.dataset.clone();
                builder.dataset.time_basis = basis.clone();
                // Calendar dates and instants cannot collide with naive-clock products.
                builder
                    .dataset
                    .product
                    .push_str(&format!(";time={}", basis.kind()));
                builder.dataset.id = format!(
                    "uniplu-br/{}/{}/rain_mm",
                    builder.dataset.product,
                    component(&code)
                );
                builder
            });
            builder.push(&label, number(&b, "rain_mm", i)?)?;
        }
        for builder in builders.into_values() {
            emit(builder.finish()?)?;
        }
    }
    Ok(())
}
fn year_selected(r: &Request, name: &str) -> bool {
    let Some(stem) = Path::new(name).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some((state, year)) = stem.rsplit_once('_') else {
        return false;
    };
    state.len() == 2
        && state.bytes().all(|b| b.is_ascii_uppercase())
        && year
            .parse::<i32>()
            .is_ok_and(|y| r.range.start.year() <= y && y <= r.range.end.year())
}
fn unpack_member<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    index: usize,
    dest: &Path,
) -> Result<()> {
    let mut member = zip.by_index(index)?;
    ensure!(
        member.size() <= MAX_MEMBER,
        "UNIPLU-BR member exceeds 4 GiB"
    );
    let copied = std::io::copy(
        &mut member.by_ref().take(MAX_MEMBER + 1),
        &mut File::create(dest)?,
    )?;
    ensure!(copied <= MAX_MEMBER, "UNIPLU-BR member exceeds 4 GiB");
    Ok(())
}
fn archive(
    r: &Request,
    path: &Path,
    scratch: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut info = None;
    let mut data = None;
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name().to_string();
        match Path::new(&name).file_name().and_then(|s| s.to_str()) {
            Some("table_info.parquet") => {
                ensure!(info.replace(i).is_none(), "duplicate table_info.parquet");
            }
            Some("table_data.parquet") => {
                ensure!(data.replace(i).is_none(), "duplicate table_data.parquet");
            }
            _ => {}
        }
    }
    if let (Some(info), Some(data)) = (info, data) {
        let temp = tempfile::tempdir_in(scratch)?;
        unpack_member(&mut zip, info, &temp.path().join("table_info.parquet"))?;
        unpack_member(&mut zip, data, &temp.path().join("table_data.parquet"))?;
        return tables(
            r,
            &temp.path().join("table_info.parquet"),
            &temp.path().join("table_data.parquet"),
            emit,
        );
    }
    ensure!(
        info.is_none() && data.is_none(),
        "incomplete Parquet table pair"
    );
    let mut found = false;
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name().to_string();
        if !name.ends_with(".zip") || !year_selected(r, &name) {
            continue;
        }
        found = true;
        let temp = tempfile::tempdir_in(scratch)?;
        let nested = temp.path().join("state-year.zip");
        unpack_member(&mut zip, i, &nested)?;
        // State/year archives must contain tables, never recursively nested archives.
        let child = zip::ZipArchive::new(File::open(&nested)?)?;
        ensure!(
            child
                .file_names()
                .any(|n| n.ends_with("table_data.parquet")),
            "nested UNIPLU-BR archive has no data table"
        );
        archive(r, &nested, scratch, emit)?;
    }
    if !found {
        ensure!(
            zip.file_names().any(|n| n.ends_with(".zip")),
            "not a UNIPLU-BR archive"
        );
    }
    Ok(())
}
pub fn import_file(
    r: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(r)?;
    let scratch = Path::new("runs/uniplu-br");
    std::fs::create_dir_all(scratch)?;
    if path.is_dir() {
        tables(
            r,
            &path.join("table_info.parquet"),
            &path.join("table_data.parquet"),
            emit,
        )?;
    } else {
        archive(r, path, scratch, emit)?;
    }
    Ok(Vec::new())
}
fn fetch_url(
    r: &Request,
    path: &Path,
    url: &str,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(r)?;
    std::fs::create_dir_all(path)?;
    let mut response = crate::acquisition::common::http::send(
        crate::acquisition::common::http::client(30, 7200, true)?.get(url),
    )?;
    let mut temp = tempfile::NamedTempFile::new_in(path)?;
    std::io::copy(&mut response, &mut temp)?;
    temp.flush()?;
    let saved = path.join("uniplu-br-v1.zip");
    temp.persist(&saved)?;
    archive(r, &saved, path, emit)?;
    Ok(Vec::new())
}
pub fn fetch(
    r: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    fetch_url(r, path, URL, emit)
}

fn catalog_tables(info: &Path) -> Result<Vec<crate::acquisition::CatalogEntry>> {
    let mut entries = Vec::new();
    for batch in batches(info)? {
        let b = batch?;
        for i in 0..b.num_rows() {
            let mut station = crate::store::Station::new("uniplu-br", text(&b, "gauge_code", i)?);
            station.municipality = optional_text(&b, "city", i)?;
            station.uf = optional_text(&b, "state", i)?;
            station.latitude = number(&b, "lat", i)?;
            station.longitude = number(&b, "long", i)?;
            station.elevation_m = number(&b, "elevation", i)?;
            entries.push(crate::acquisition::CatalogEntry {
                station,
                catalog_id: None,
                network: Some(text(&b, "network", i)?),
                cadence_seconds: text(&b, "time_step", i)?
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .and_then(|n| n.checked_mul(60)),
                first: None,
                last: None,
            });
        }
    }
    Ok(entries)
}
fn visit_tables(
    request: &Request,
    options: &crate::acquisition::AcquisitionOptions,
    path: &Path,
    scratch: &Path,
    visit: &mut dyn FnMut(&Path, &Path) -> Result<()>,
) -> Result<()> {
    if path.is_dir() {
        return visit(
            &path.join("table_info.parquet"),
            &path.join("table_data.parquet"),
        );
    }
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let info = zip
        .file_names()
        .position(|n| n.ends_with("table_info.parquet"));
    let data = zip
        .file_names()
        .position(|n| n.ends_with("table_data.parquet"));
    if let (Some(info), Some(data)) = (info, data) {
        let temp = tempfile::tempdir_in(scratch)?;
        let i = temp.path().join("table_info.parquet");
        let d = temp.path().join("table_data.parquet");
        unpack_member(&mut zip, info, &i)?;
        unpack_member(&mut zip, data, &d)?;
        return visit(&i, &d);
    }
    ensure!(
        info.is_none() && data.is_none(),
        "incomplete Parquet table pair"
    );
    ensure!(
        zip.file_names().any(|n| n.ends_with(".zip")),
        "not a UNIPLU-BR archive"
    );
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name().to_string();
        if !name.ends_with(".zip") || !year_selected(request, &name) {
            continue;
        }
        let state = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once('_'))
            .map(|(s, _)| s);
        if !options.filter.states.is_empty()
            && !state.is_some_and(|state| {
                options.filter.states.iter().any(|s| {
                    crate::acquisition::state_code(s) == crate::acquisition::state_code(state)
                })
            })
        {
            continue;
        }
        let temp = tempfile::tempdir_in(scratch)?;
        let nested = temp.path().join("state-year.zip");
        unpack_member(&mut zip, i, &nested)?;
        let child = zip::ZipArchive::new(File::open(&nested)?)?;
        ensure!(
            child
                .file_names()
                .any(|n| n.ends_with("table_data.parquet")),
            "nested UNIPLU-BR archive has no data table"
        );
        visit_tables(request, options, &nested, scratch, visit)?;
    }
    Ok(())
}
fn retained(path: &Path, reuse: bool) -> Result<std::path::PathBuf> {
    let file = path.join("uniplu-br-v1.zip");
    crate::acquisition::bulk::download(URL, &file, reuse, 4 * 1024 * 1024 * 1024)?;
    Ok(file)
}
pub(crate) fn discover(
    request: &Request,
    path: &Path,
    options: &crate::acquisition::AcquisitionOptions,
) -> Result<Vec<crate::acquisition::CatalogEntry>> {
    let input = retained(path, options.reuse_downloads)?;
    let mut entries = Vec::new();
    visit_tables(request, options, &input, path, &mut |info, _| {
        entries.extend(catalog_tables(info)?);
        Ok(())
    })?;
    // Different published cadence/metadata entries remain visible to callers.
    Ok(entries)
}
pub(crate) fn bulk(
    intake: &mut crate::acquisition::bulk::Intake<'_>,
    file: Option<&Path>,
) -> Result<()> {
    let request = intake.request;
    validate(request)?;
    let input = if let Some(file) = file {
        file.to_path_buf()
    } else {
        retained(intake.downloads, intake.options.reuse_downloads)?
    };
    let options = intake.options;
    let scratch = intake.downloads;
    let mut found = std::collections::BTreeSet::new();
    visit_tables(request, options, &input, scratch, &mut |info, data| {
        let catalog = catalog_tables(info)?;
        found.extend(catalog.iter().map(|e| e.station.code.clone()));
        let selected: std::collections::BTreeSet<_> = catalog
            .iter()
            .filter(|e| {
                (request.stations.is_empty() || request.stations.contains(&e.station.code))
                    && options.filter.matches_catalog(e)
            })
            .map(|e| e.station.code.clone())
            .collect();
        if selected.is_empty() {
            intake.issue(
                None,
                None,
                request.range,
                "empty",
                "no UNIPLU station metadata matches selection",
            )?;
            return Ok(());
        }
        let reader = batches(data)?;
        let schema = reader.schema();
        let dtype = schema.field_with_name("datetime")?.data_type();
        let mut gauges = BTreeMap::new();
        let mut failed = BTreeMap::new();
        for code in &selected {
            let mut one = request.clone();
            one.stations = vec![code.clone()];
            match metadata(&one, info, dtype) {
                Ok(g) => gauges.extend(g),
                Err(e) => {
                    failed.insert(code.clone(), format!("{e:#}"));
                }
            }
        }
        let mut stage = crate::acquisition::bulk::Stage::new(scratch)?;
        for batch in reader {
            let b = batch?;
            let mut builders = BTreeMap::<String, SeriesBuilder>::new();
            for i in 0..b.num_rows() {
                let code = text(&b, "gauge_code", i)?;
                let Some(gauge) = gauges.get(&code) else {
                    continue;
                };
                if failed.contains_key(&code) {
                    continue;
                }
                let parsed = (|| -> Result<()> {
                    let (label, basis, date) = time(&b, i, gauge.utc)?;
                    if !request.range.contains(date) {
                        return Ok(());
                    }
                    let builder = builders.entry(code.clone()).or_insert_with(|| {
                        let mut builder = SeriesBuilder::new(
                            "unused",
                            "uniplu-br",
                            "unused",
                            &code,
                            "rain_mm",
                            "mm",
                            "as_published",
                            basis.clone(),
                        );
                        builder.dataset = gauge.dataset.clone();
                        builder.dataset.time_basis = basis.clone();
                        builder
                            .dataset
                            .product
                            .push_str(&format!(";time={}", basis.kind()));
                        builder.dataset.id = format!(
                            "uniplu-br/{}/{}/rain_mm",
                            builder.dataset.product,
                            component(&code)
                        );
                        builder
                    });
                    builder.push(&label, number(&b, "rain_mm", i)?)?;
                    Ok(())
                })();
                if let Err(e) = parsed {
                    failed.insert(code.clone(), format!("{e:#}"));
                }
            }
            for (code, builder) in builders {
                if failed.contains_key(&code) {
                    continue;
                }
                if let Err(e) = stage.push(request, options, builder.finish()?) {
                    if e.chain()
                        .any(|e| e.is::<rusqlite::Error>() || e.is::<std::io::Error>())
                    {
                        return Err(e);
                    }
                    failed.insert(code, format!("{e:#}"));
                }
            }
        }
        for code in selected {
            if let Some(error) = failed.remove(&code) {
                intake.issue(Some(&code), Some("rain_mm"), request.range, "failed", error)?;
            } else {
                stage.publish(intake, Some(&code), Some("rain_mm"), request.range)?;
            }
        }
        Ok(())
    })?;
    for code in &request.stations {
        if !found.contains(code) {
            intake.issue(
                Some(code),
                None,
                request.range,
                "failed",
                "station absent from selected UNIPLU inputs",
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{DateRange, Source};
    use arrow_schema::{Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::{io::Write, sync::Arc};
    fn request() -> Request {
        Request::new(
            Source::UnipluBr,
            DateRange::new(
                NaiveDate::from_ymd_opt(1885, 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
            )
            .unwrap(),
        )
    }
    fn temp() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }
    fn write(path: &Path, columns: Vec<(&str, Arc<dyn Array>)>) {
        let schema = Arc::new(Schema::new(
            columns
                .iter()
                .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
                .collect::<Vec<_>>(),
        ));
        let b = RecordBatch::try_new(
            schema.clone(),
            columns.into_iter().map(|(_, a)| a).collect(),
        )
        .unwrap();
        let mut writer = ArrowWriter::try_new(File::create(path).unwrap(), schema, None).unwrap();
        writer.write(&b).unwrap();
        writer.close().unwrap();
    }
    fn native(path: &Path, n: usize) {
        let codes = [
            "CEMADEN",
            "INMET subdiário",
            "INMET diário",
            "Hidroweb diário",
            "Telemetria",
            "ICEA",
        ];
        let strings = |s: Vec<&str>| Arc::new(StringArray::from(s)) as Arc<dyn Array>;
        let doubles = |v: Vec<f64>| Arc::new(Float64Array::from(v)) as Arc<dyn Array>;
        write(
            &path.join("table_info.parquet"),
            vec![
                ("gauge_code", strings(vec!["1", "2", "3", "4", "5", "6"])),
                ("city", strings(vec!["City"; 6])),
                ("state", strings(vec!["AC"; 6])),
                ("lat", doubles(vec![-9.; 6])),
                ("long", doubles(vec![-70.; 6])),
                ("elevation", doubles(vec![42.; 6])),
                ("UTC", Arc::new(Int64Array::from(vec![-5, -4, -3, 0, 1, 2]))),
                ("network", strings(codes.to_vec())),
                ("responsible", strings(codes.to_vec())),
                (
                    "time_step",
                    strings(vec!["10", "60", "1440", "1440", "15", "60"]),
                ),
            ],
        );
        write(
            &path.join("table_data.parquet"),
            vec![
                (
                    "gauge_code",
                    Arc::new(StringArray::from(
                        (0..n)
                            .map(|i| ((i % 6) + 1).to_string())
                            .collect::<Vec<_>>(),
                    )),
                ),
                (
                    "datetime",
                    Arc::new(TimestampNanosecondArray::from(
                        (0..n)
                            .map(|i| 1_577_836_800_000_000_123i64 + i as i64 * 60_000_000_000)
                            .collect::<Vec<_>>(),
                    )),
                ),
                (
                    "rain_mm",
                    Arc::new(Float64Array::from(
                        (0..n)
                            .map(|i| match i % 4 {
                                0 => Some(0.),
                                1 => Some(-9.),
                                2 => Some(42.),
                                _ => None,
                            })
                            .collect::<Vec<_>>(),
                    )),
                ),
            ],
        );
    }
    fn zip_files(path: &Path, members: &[(&str, &Path)]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, input) in members {
            zip.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            zip.write_all(&std::fs::read(input).unwrap()).unwrap();
        }
        zip.finish().unwrap();
    }
    #[test]
    fn actual_original_fixture_and_collection() {
        let r = request();
        let mut batches = Vec::new();
        let scratch = temp();
        archive(
            &r,
            Path::new("tests/fixtures/uniplu-br/AC_1961.zip"),
            scratch.path(),
            &mut |b| {
                batches.push(b);
                Ok(())
            },
        )
        .unwrap();
        assert!(!batches.is_empty());
        let networks: std::collections::BTreeSet<_> = batches
            .iter()
            .map(|b| b.dataset.attributes["network"].as_str())
            .collect();
        assert_eq!(
            networks,
            ["Hidroweb diário", "INMET diário"].into_iter().collect()
        );
        assert!(batches.iter().all(|b| b.dataset.time_basis
            == TimeBasis::LocalDateTime {
                timezone: Timezone::FixedOffset(-18000)
            }));
        assert!(
            batches
                .iter()
                .flat_map(|b| &b.block.times)
                .any(|t| t == "1961-01-02T00:00:00.000000000")
        );
        let temp = temp();
        let mut c = crate::store::Collection::create(temp.path().join("collection")).unwrap();
        for b in &batches {
            b.store(&mut c).unwrap();
        }
        assert_eq!(c.list().unwrap().len(), batches.len());
    }
    #[test]
    fn native_networks_values_precision_filters_and_bounded_batches() {
        let temp = temp();
        native(temp.path(), CHUNK * 3 + 1);
        let mut all = Vec::new();
        tables(
            &request(),
            &temp.path().join("table_info.parquet"),
            &temp.path().join("table_data.parquet"),
            &mut |b| {
                all.push(b);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            all.iter().map(|b| b.block.times.len()).sum::<usize>(),
            CHUNK * 3 + 1
        );
        assert!(all.iter().all(|b| b.block.times.len() <= CHUNK));
        let products: std::collections::BTreeSet<_> =
            all.iter().map(|b| &b.dataset.product).collect();
        assert_eq!(products.len(), 6);
        assert!(
            all.iter()
                .flat_map(|b| &b.block.times)
                .all(|t| t.ends_with("000000123"))
        );
        assert!(
            all.iter()
                .flat_map(|b| &b.block.values)
                .any(|v| *v == Some(-9.))
        );
        assert!(
            all.iter()
                .flat_map(|b| &b.block.values)
                .any(Option::is_none)
        );
        let mut r = request();
        r.stations = vec!["1".into()];
        r.range.end = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        let mut count = 0;
        tables(
            &r,
            &temp.path().join("table_info.parquet"),
            &temp.path().join("table_data.parquet"),
            &mut |b| {
                assert_eq!(b.dataset.station.as_ref().unwrap().code, "1");
                assert!(b.block.times.iter().all(|t| t.starts_with("2020-01-01")));
                count += b.block.times.len();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 240);
        r.variables = vec!["temperature".into()];
        assert!(validate(&r).is_err());
        r.variables.clear();
        r.source_timezone = Some(Timezone::utc());
        assert!(validate(&r).is_err());
    }
    #[test]
    fn outer_zip_year_filter_and_mock_fetch() {
        let temp = temp();
        native(temp.path(), 12);
        let inner = temp.path().join("AC_2020.zip");
        zip_files(
            &inner,
            &[
                (
                    "table_info.parquet",
                    &temp.path().join("table_info.parquet"),
                ),
                (
                    "table_data.parquet",
                    &temp.path().join("table_data.parquet"),
                ),
            ],
        );
        let bad = temp.path().join("bad");
        std::fs::write(&bad, "must never decode").unwrap();
        let outer = temp.path().join("original.zip");
        zip_files(
            &outer,
            &[
                ("original/AC_2020.zip", &inner),
                ("original/AC_1900.zip", &bad),
            ],
        );
        let mut r = request();
        r.range.start = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        let body = std::fs::read(&outer).unwrap();
        let (url, server) = crate::acquisition::common::http::test_support::server(vec![
            crate::acquisition::common::http::test_support::response("200 OK", &[], &body),
        ]);
        let mut count = 0;
        fetch_url(&r, &temp.path().join("downloads"), &url, &mut |b| {
            count += b.block.times.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 12);
        server.join().unwrap();
    }
    #[test]
    fn invalid_offsets_and_ambiguous_station_metadata_are_rejected() {
        let temp = temp();
        native(temp.path(), 12);
        let info = temp.path().join("table_info.parquet");
        let b = batches(&info).unwrap().next().unwrap().unwrap();
        let schema = b.schema();
        let mut columns: Vec<_> = schema
            .fields()
            .iter()
            .zip(b.columns())
            .map(|(f, a)| (f.name().as_str(), a.clone()))
            .collect();
        let index = schema.index_of("UTC").unwrap();
        columns[index].1 = Arc::new(Int64Array::from(vec![-25, -4, -3, 0, 1, 2]));
        write(&info, columns);
        assert!(
            metadata(
                &request(),
                &info,
                &DataType::Timestamp(TimeUnit::Nanosecond, None)
            )
            .unwrap_err()
            .to_string()
            .contains("invalid UTC")
        );
        native(temp.path(), 12);
        let b = batches(&info).unwrap().next().unwrap().unwrap();
        let schema = b.schema();
        let mut columns: Vec<_> = schema
            .fields()
            .iter()
            .zip(b.columns())
            .map(|(f, a)| (f.name().as_str(), a.clone()))
            .collect();
        let index = schema.index_of("gauge_code").unwrap();
        columns[index].1 = Arc::new(StringArray::from(vec!["1", "1", "3", "4", "5", "6"]));
        write(&info, columns);
        assert!(
            metadata(
                &request(),
                &info,
                &DataType::Timestamp(TimeUnit::Nanosecond, None)
            )
            .unwrap_err()
            .to_string()
            .contains("ambiguous metadata")
        );
        let mut r = request();
        r.bbox = Some([-70., -10., -69., -9.]);
        assert!(validate(&r).is_err());
        r.bbox = None;
        r.pressure_levels = vec![1000];
        assert!(validate(&r).is_err());
    }
    #[test]
    fn readable_components_preserve_source_names_and_distinctions() {
        for name in ["82704", "INMET diário", "1440", "network-with-punctuation!"] {
            assert_eq!(component(name), name);
        }
        assert_eq!(component("a/b;cadence=1440%"), "a%2Fb%3Bcadence%3D1440%25");
        assert_ne!(component("a/b"), component("a%2Fb"));
        assert_eq!(component(".."), "%2E%2E");
        assert_ne!(component(".."), component("%2E%2E"));
    }
    #[test]
    fn native_dates_and_embedded_zones_do_not_require_station_utc() {
        let temp = temp();
        let stamp = 1_577_836_800_000_000_123;
        let clocks: Vec<Arc<dyn Array>> = vec![
            Arc::new(Date32Array::from(vec![18262])),
            Arc::new(Date64Array::from(vec![1_577_836_800_000])),
            Arc::new(TimestampNanosecondArray::from(vec![stamp]).with_timezone("-03:00")),
        ];
        for array in clocks {
            for utc_case in ["absent", "null", "invalid", "valid"] {
                native(temp.path(), 1);
                let info = temp.path().join("table_info.parquet");
                let b = batches(&info).unwrap().next().unwrap().unwrap();
                let schema = b.schema();
                let mut columns: Vec<_> = schema
                    .fields()
                    .iter()
                    .zip(b.columns())
                    .filter(|(f, _)| utc_case != "absent" || f.name() != "UTC")
                    .map(|(f, a)| (f.name().as_str(), a.clone()))
                    .collect();
                if let Some((_, values)) = columns.iter_mut().find(|(name, _)| *name == "UTC") {
                    if utc_case == "null" {
                        *values = Arc::new(Int64Array::from(vec![None::<i64>; 6]));
                    }
                    if utc_case == "invalid" {
                        *values = Arc::new(Int64Array::from(vec![-25; 6]));
                    }
                }
                write(&info, columns);
                let data = temp.path().join("table_data.parquet");
                write(
                    &data,
                    vec![
                        ("gauge_code", Arc::new(StringArray::from(vec!["1"]))),
                        ("datetime", array.clone()),
                        ("rain_mm", Arc::new(Float64Array::from(vec![0.]))),
                    ],
                );
                let mut output = Vec::new();
                tables(&request(), &info, &data, &mut |b| {
                    output.push(b);
                    Ok(())
                })
                .unwrap();
                assert_eq!(output.len(), 1);
                assert!(!output[0].dataset.product.contains(";utc="));
                assert_eq!(
                    output[0].dataset.attributes.get("UTC").map(String::as_str),
                    (utc_case == "valid").then_some("-5")
                );
                if matches!(array.data_type(), DataType::Date32 | DataType::Date64) {
                    assert_eq!(output[0].dataset.time_basis, TimeBasis::calendar_dates());
                    assert_eq!(output[0].block.times, ["2020-01-01"]);
                } else {
                    assert_eq!(output[0].dataset.time_basis, TimeBasis::OffsetTimestamps);
                    assert_eq!(
                        output[0].block.times,
                        ["2019-12-31T21:00:00.000000123-03:00"]
                    );
                }
                if utc_case != "valid" {
                    write(
                        &data,
                        vec![
                            ("gauge_code", Arc::new(StringArray::from(vec!["1"]))),
                            (
                                "datetime",
                                Arc::new(TimestampNanosecondArray::from(vec![stamp])),
                            ),
                            ("rain_mm", Arc::new(Float64Array::from(vec![0.]))),
                        ],
                    );
                    let error = tables(&request(), &info, &data, &mut |_| Ok(())).unwrap_err();
                    assert!(error.to_string().contains("UTC offset for naive datetime"));
                }
            }
        }
    }
    #[test]
    fn historical_embedded_offsets_with_seconds_are_rejected() {
        let stamp = DateTime::parse_from_rfc3339("1900-01-01T00:00:00+00:00")
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap();
        let schema = Arc::new(Schema::new(vec![Field::new(
            "datetime",
            DataType::Timestamp(TimeUnit::Nanosecond, Some("America/Sao_Paulo".into())),
            false,
        )]));
        let b = RecordBatch::try_new(
            schema,
            vec![Arc::new(
                TimestampNanosecondArray::from(vec![stamp]).with_timezone("America/Sao_Paulo"),
            )],
        )
        .unwrap();
        assert!(
            time(&b, 0, None)
                .unwrap_err()
                .to_string()
                .contains("historical offset with seconds")
        );
        let b = RecordBatch::try_new(
            Arc::new(Schema::new(vec![Field::new(
                "datetime",
                DataType::Timestamp(TimeUnit::Nanosecond, None),
                false,
            )])),
            vec![Arc::new(TimestampNanosecondArray::from(vec![stamp]))],
        )
        .unwrap();
        assert_eq!(
            time(&b, 0, Some(-18000)).unwrap().0,
            "1900-01-01T00:00:00.000000000"
        );
        assert!(time(&b, 0, None).is_err());
    }
    #[test]
    fn date_only_and_embedded_offset_have_single_authority() {
        let make = |array: Arc<dyn Array>| {
            RecordBatch::try_new(
                Arc::new(Schema::new(vec![Field::new(
                    "datetime",
                    array.data_type().clone(),
                    false,
                )])),
                vec![array],
            )
            .unwrap()
        };
        let b = make(Arc::new(Date32Array::from(vec![0])));
        let (label, basis, _) = time(&b, 0, Some(-18000)).unwrap();
        assert_eq!(label, "1970-01-01");
        assert_eq!(basis, TimeBasis::calendar_dates());
        let b = make(Arc::new(
            TimestampNanosecondArray::from(vec![123]).with_timezone("-03:00"),
        ));
        let (label, basis, _) = time(&b, 0, Some(-18000)).unwrap();
        assert_eq!(label, "1969-12-31T21:00:00.000000123-03:00");
        assert_eq!(basis, TimeBasis::OffsetTimestamps);
    }
}

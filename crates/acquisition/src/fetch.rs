use crate::ana_hidroweb::{
    self, PortalConfig, RequestRateLimiter, fetch_public_authenticated_json,
};
use crate::{
    Batch, DateRange, ForecastProvider, ana_conventional, ana_telemetry, grid,
    http::{ProviderClient, SourceClient},
    inmet, station,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Days, Utc};
use chua_store::Collection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
    str::FromStr,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    AnaConventional,
    AnaTelemetry,
    AnaXml,
    InmetAutomatic,
    Bndmet,
    Ons,
    Imerg,
    Ecmwf,
    Noaa,
}
impl FromStr for Source {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "ana-conventional" => Self::AnaConventional,
            "ana-telemetry" => Self::AnaTelemetry,
            "ana-xml" => Self::AnaXml,
            "inmet-automatic" => Self::InmetAutomatic,
            "bndmet" => Self::Bndmet,
            "ons" => Self::Ons,
            "imerg" => Self::Imerg,
            "ecmwf" => Self::Ecmwf,
            "noaa" => Self::Noaa,
            _ => bail!("unknown source {s:?}"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub source: Source,
    pub range: DateRange,
    /// Empty selects all available stations where the provider supports discovery.
    pub stations: Vec<String>,
    /// Empty selects all implemented variables from this source.
    pub variables: Vec<String>,
    pub bbox: Option<[f64; 4]>,
    pub cycle: Option<DateTime<Utc>>,
}
impl Request {
    pub fn new(source: Source, range: DateRange) -> Self {
        Self {
            source,
            range,
            stations: Vec::new(),
            variables: Vec::new(),
            bbox: None,
            cycle: None,
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(self.range.start <= self.range.end, "start is after end");
        for code in &self.stations {
            ensure!(
                !code.is_empty()
                    && code.len() <= 32
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid station identifier"
            );
        }
        if matches!(
            self.source,
            Source::AnaConventional | Source::AnaTelemetry | Source::AnaXml
        ) {
            ensure!(
                self.stations
                    .iter()
                    .all(|s| s.bytes().all(|b| b.is_ascii_digit())),
                "ANA station codes must contain digits"
            );
        }
        if let Some(bbox) = self.bbox {
            grid::validate_bbox(bbox)?;
        }
        let allowed: Vec<_> = match self.source {
            Source::AnaConventional | Source::AnaTelemetry | Source::AnaXml => {
                vec!["rain", "level", "flow"]
            }
            Source::InmetAutomatic => inmet::VARIABLES.iter().map(|v| v.code).collect(),
            Source::Bndmet => vec!["rain", "wind_speed", "wind_direction"],
            Source::Ons => vec!["inflow", "outflow"],
            Source::Imerg => vec!["precipitation_rate"],
            Source::Ecmwf | Source::Noaa => vec!["rain"],
        };
        for v in &self.variables {
            ensure!(
                allowed.contains(&v.as_str()),
                "unsupported variable {v:?} for {:?}",
                self.source
            );
        }
        Ok(())
    }
    fn selected(&self, batch: &Batch) -> bool {
        self.variables.is_empty() || self.variables.contains(&batch.dataset.variable)
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub batches: usize,
    pub samples: usize,
    pub warnings: Vec<String>,
}
fn store(
    request: &Request,
    collection: &mut Collection,
    report: &mut Report,
    mut batch: Batch,
) -> Result<()> {
    if !request.selected(&batch) {
        return Ok(());
    }
    let frame = batch.block.frame_size();
    let mut times = Vec::new();
    let mut values = Vec::new();
    for (i, time) in batch.block.times.iter().enumerate() {
        let date = chrono::NaiveDate::parse_from_str(
            time.get(..10).context("short source timestamp")?,
            "%Y-%m-%d",
        )?;
        if request.range.contains(date) {
            times.push(time.clone());
            values.extend_from_slice(&batch.block.values[i * frame..(i + 1) * frame]);
        }
    }
    if times.is_empty() {
        return Ok(());
    }
    batch.block.times = times;
    batch.block.values = values;
    batch.store(collection)?;
    report.batches += 1;
    report.samples += batch.block.times.len();
    Ok(())
}

/// Import retained provider files through exactly the same parsers as acquisition.
/// Downloads are not required for using the library or testing the data pipeline.
pub fn import_file(collection: &mut Collection, request: &Request, path: &Path) -> Result<Report> {
    request.validate()?;
    let mut report = Report::default();
    let mut emit = |batch| store(request, collection, &mut report, batch);
    let station = || {
        ensure!(
            request.stations.len() == 1,
            "this source file requires exactly one explicit station"
        );
        request
            .stations
            .first()
            .map(String::as_str)
            .context("this source file requires an explicit station")
    };
    match request.source {
        Source::AnaConventional => {
            let code = station()?;
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
            {
                let warnings =
                    ana_conventional::parse_zip(File::open(path)?, code, request.range, &mut emit)?;
                report.warnings.extend(warnings);
            } else {
                let name = path.file_name().unwrap().to_string_lossy();
                let variable = if name.to_ascii_lowercase().contains("chuvas") {
                    "rain"
                } else if name.to_ascii_lowercase().contains("cotas") {
                    "level"
                } else if name.to_ascii_lowercase().contains("vazoes") {
                    "flow"
                } else {
                    bail!("name ANA CSV as Chuvas.csv, Cotas.csv or Vazoes.csv")
                };
                let (batches, warnings) = ana_conventional::parse_csv(
                    &std::fs::read(path)?,
                    code,
                    variable,
                    request.range,
                )?;
                for batch in batches {
                    emit(batch)?;
                }
                report.warnings.extend(warnings);
            }
        }
        Source::InmetAutomatic => {
            let stations = (!request.stations.is_empty())
                .then(|| request.stations.iter().cloned().collect::<HashSet<_>>());
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
            {
                let found = inmet::parse_zip(
                    File::open(path)?,
                    stations.as_ref(),
                    request.range,
                    &mut emit,
                )?;
                if let Some(stations) = stations {
                    for station in stations {
                        ensure!(
                            found.contains(&station),
                            "INMET archive has no CSV for {station}"
                        );
                    }
                }
            } else {
                for batch in inmet::parse_csv(
                    File::open(path)?,
                    &path.to_string_lossy(),
                    stations.as_ref(),
                    request.range,
                )? {
                    emit(batch)?;
                }
            }
        }
        Source::AnaTelemetry => {
            let bytes = std::fs::read(path)?;
            let value: serde_json::Value = serde_json::from_slice(&bytes)?;
            let id = value
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.get("id"))
                .context("ANA file has no internal station ID")?;
            let id = id
                .as_str()
                .map(str::to_owned)
                .or_else(|| id.as_u64().map(|v| v.to_string()))
                .context("invalid internal ID")?;
            for batch in ana_telemetry::parse(&bytes, station()?, &id, request.range)? {
                emit(batch)?;
            }
        }
        Source::AnaXml => {
            for batch in station::ana_xml(&std::fs::read(path)?, station()?, request.range)? {
                emit(batch)?;
            }
        }
        Source::Bndmet => {
            ensure!(
                request.variables.len() == 1,
                "BNDMET file import requires one variable"
            );
            let product = match request.variables[0].as_str() {
                "rain" => station::BndmetProduct::Rain,
                "wind_speed" => station::BndmetProduct::Speed,
                "wind_direction" => station::BndmetProduct::Direction,
                _ => unreachable!(),
            };
            for batch in station::bndmet(&std::fs::read(path)?, station()?, product, request.range)?
            {
                emit(batch)?;
            }
        }
        Source::Ons => {
            for batch in station::ons(
                File::open(path)?,
                &request.stations.iter().cloned().collect(),
                request.range,
            )? {
                emit(batch)?;
            }
        }
        Source::Imerg => emit(grid::imerg(
            path,
            request
                .cycle
                .context("IMERG file import requires its source start time in --cycle")?,
            request.bbox.context("IMERG requires bbox")?,
        )?)?,
        Source::Ecmwf | Source::Noaa => {
            for batch in grid::forecast(
                path,
                if request.source == Source::Ecmwf {
                    ForecastProvider::Ecmwf
                } else {
                    ForecastProvider::Noaa
                },
                request.bbox.context("forecast import requires bbox")?,
            )? {
                emit(batch)?;
            }
        }
    }
    Ok(report)
}

/// Fetch provider data, using a caller-selected temporary download directory.
/// Only current canonical data remains in the collection after acquisition.
pub fn fetch(collection: &mut Collection, request: &Request, downloads: &Path) -> Result<Report> {
    request.validate()?;
    std::fs::create_dir_all(downloads)?;
    let mut report = Report::default();
    match request.source {
        Source::AnaConventional | Source::AnaTelemetry => {
            fetch_hidroweb(collection, request, &mut report)?
        }
        Source::InmetAutomatic => {
            let client = reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .timeout(Duration::from_secs(600))
                .build()?;
            let stations = (!request.stations.is_empty())
                .then(|| request.stations.iter().cloned().collect::<HashSet<_>>());
            let mut found = HashSet::new();
            for year in request.range.start.year()..=request.range.end.year() {
                ensure!(year >= 2000, "INMET automatic archives start in 2000");
                let mut file = tempfile::NamedTempFile::new_in(downloads)?;
                let response = client
                    .get(format!(
                        "https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip"
                    ))
                    .send()
                    .map_err(|e| e.without_url())?
                    .error_for_status()
                    .map_err(|e| e.without_url())?;
                let bytes =
                    std::io::copy(&mut response.take(4 * 1024 * 1024 * 1024 + 1), &mut file)?;
                ensure!(
                    bytes <= 4 * 1024 * 1024 * 1024,
                    "INMET archive exceeds download limit"
                );
                file.rewind()?;
                found.extend(inmet::parse_zip(
                    file.as_file_mut(),
                    stations.as_ref(),
                    request.range,
                    |batch| store(request, collection, &mut report, batch),
                )?);
            }
            if let Some(stations) = stations {
                for station in stations {
                    ensure!(
                        found.contains(&station),
                        "INMET archives have no CSV for {station}"
                    );
                }
            }
        }
        Source::AnaXml => {
            ensure!(
                !request.stations.is_empty(),
                "ANA XML requires explicit stations"
            );
            let client = ProviderClient::new()?;
            for code in &request.stations {
                for range in windows(request.range, 30) {
                    let bytes =
                        client.ana(code, range.start, range.end, Duration::from_secs(120))?;
                    for batch in station::ana_xml(&bytes, code, range)? {
                        store(request, collection, &mut report, batch)?;
                    }
                }
            }
        }
        Source::Bndmet => {
            ensure!(
                !request.stations.is_empty(),
                "BNDMET requires explicit stations"
            );
            let client = SourceClient::new()?;
            let key = credential("INMET_API_KEY", "")?;
            for code in &request.stations {
                for range in windows(request.range, 30) {
                    for product in [
                        station::BndmetProduct::Rain,
                        station::BndmetProduct::Speed,
                        station::BndmetProduct::Direction,
                    ] {
                        if !request.variables.is_empty()
                            && !request.variables.iter().any(|v| v == product.variable())
                        {
                            continue;
                        }
                        let bytes =
                            client.bndmet(&key, code, product.code(), range.start, range.end)?;
                        for batch in station::bndmet(&bytes, code, product, range)? {
                            store(request, collection, &mut report, batch)?;
                        }
                    }
                }
            }
        }
        Source::Ons => {
            let client = SourceClient::new()?;
            let reservoirs: BTreeSet<_> = request.stations.iter().cloned().collect();
            let mut month = request.range.start.with_day(1).unwrap();
            while month <= request.range.end {
                let bytes = client.ons(month)?;
                for batch in station::ons(bytes.as_slice(), &reservoirs, request.range)? {
                    store(request, collection, &mut report, batch)?;
                }
                month = month
                    .checked_add_months(chrono::Months::new(1))
                    .context("month overflow")?;
            }
        }
        Source::Imerg => {
            let client = SourceClient::new()?;
            let token = credential("EARTHDATA_TOKEN", "Bearer ")?;
            let bbox = request.bbox.context("IMERG requires bbox")?;
            // One day stays within the catalog's 2,000-entry page limit.
            for range in windows(request.range, 1) {
                let start = range.start.and_hms_opt(0, 0, 0).unwrap().and_utc();
                let end = range
                    .end
                    .succ_opt()
                    .context("date overflow")?
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_utc();
                let bytes = client.imerg_catalog(&format!(
                    "{},{}",
                    start.to_rfc3339(),
                    end.to_rfc3339()
                ))?;
                for (time, granule) in
                    crate::imerg::imerg_catalog(&bytes, start, end).map_err(anyhow::Error::msg)?
                {
                    let bytes = client.imerg_granule(&granule.url, &token)?;
                    let mut file = tempfile::NamedTempFile::new_in(downloads)?;
                    file.write_all(&bytes)?;
                    store(
                        request,
                        collection,
                        &mut report,
                        grid::imerg(file.path(), time, bbox)?,
                    )?;
                }
            }
        }
        Source::Ecmwf | Source::Noaa => {
            let client = ProviderClient::new()?;
            let provider = if request.source == Source::Ecmwf {
                ForecastProvider::Ecmwf
            } else {
                ForecastProvider::Noaa
            };
            let cycle = request
                .cycle
                .context("forecast acquisition requires --cycle")?;
            let bbox = request.bbox.context("forecast requires bbox")?;
            for lead in crate::http::forecast_leads(provider) {
                let valid = cycle + chrono::Duration::hours(lead);
                if !request.range.contains(valid.date_naive()) {
                    continue;
                }
                let bytes = client.forecast(provider, cycle, lead, bbox)?;
                let mut file = tempfile::NamedTempFile::new_in(downloads)?;
                file.write_all(&bytes)?;
                for batch in grid::forecast(file.path(), provider, bbox)? {
                    store(request, collection, &mut report, batch)?;
                }
                if provider == ForecastProvider::Noaa {
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
        }
    }
    Ok(report)
}
fn credential(name: &str, prefix: &str) -> Result<reqwest::header::HeaderValue> {
    let value = std::env::var(name).with_context(|| format!("set {name} for this source"))?;
    ensure!(!value.trim().is_empty(), "empty {name}");
    let mut header = reqwest::header::HeaderValue::from_str(&format!("{prefix}{}", value.trim()))
        .with_context(|| format!("invalid {name}"))?;
    header.set_sensitive(true);
    Ok(header)
}
fn windows(range: DateRange, days: u64) -> Vec<DateRange> {
    let mut ranges = Vec::new();
    let mut start = range.start;
    while start <= range.end {
        let end = start
            .checked_add_days(Days::new(days - 1))
            .unwrap_or(range.end)
            .min(range.end);
        ranges.push(DateRange { start, end });
        let Some(next) = end.succ_opt() else { break };
        start = next;
    }
    ranges
}

fn fetch_hidroweb(
    collection: &mut Collection,
    request: &Request,
    report: &mut Report,
) -> Result<()> {
    const API: &str = "https://www.snirh.gov.br/hidroweb/rest/api/";
    let client = ana_hidroweb::portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(&client, "fetch", &mut limiter)?;
    if request.source == Source::AnaConventional {
        let catalog = if request.stations.is_empty() {
            conventional_codes(&client, &portal, &mut limiter)?
        } else {
            request
                .stations
                .iter()
                .map(|s| (s.clone(), std::collections::BTreeMap::new()))
                .collect()
        };
        for (code, metadata) in catalog {
            let url = format!(
                "{API}documento/download/files?codigoestacao={code}&tipodocumento=csv&forcenewfiles=N"
            );
            let bytes = fetch_public_authenticated_json(
                &client,
                &portal,
                "fetch",
                &mut limiter,
                &url,
                64 * 1024 * 1024,
                "downloading ANA conventional archive",
            )?;
            let warnings = ana_conventional::parse_zip(
                std::io::Cursor::new(bytes),
                &code,
                request.range,
                |mut batch| {
                    batch.dataset.attributes.extend(metadata.clone());
                    store(request, collection, report, batch)
                },
            )?;
            report.warnings.extend(warnings);
        }
    } else {
        let mut stations = Vec::new();
        if request.stations.is_empty() {
            stations = ana_telemetry::catalog_stations(
                &client,
                &portal,
                "fetch",
                &mut limiter,
                API,
                None,
            )?;
        } else {
            for code in &request.stations {
                let found = ana_telemetry::catalog_stations(
                    &client,
                    &portal,
                    "fetch",
                    &mut limiter,
                    API,
                    Some(code),
                )?;
                ensure!(
                    found.len() == 1,
                    "ANA telemetry station {code} was not uniquely found"
                );
                stations.extend(found);
            }
        }
        for station in stations {
            for range in windows(request.range, 365) {
                let start = range.start.pred_opt().context("date overflow")?;
                let end = range
                    .end
                    .checked_add_days(Days::new(2))
                    .context("date overflow")?;
                let mut url = reqwest::Url::parse(API)?.join("documento/gerarTelemetricas")?;
                url.query_pairs_mut()
                    .append_pair("codigosEstacoes", &station.id)
                    .append_pair("tipoArquivo", "3")
                    .append_pair("periodoInicial", &format!("{start}T00:00:00.000Z"))
                    .append_pair("periodoFinal", &format!("{end}T00:00:00.000Z"));
                let bytes = fetch_public_authenticated_json(
                    &client,
                    &portal,
                    "fetch",
                    &mut limiter,
                    url.as_str(),
                    64 * 1024 * 1024,
                    "downloading ANA telemetry",
                )?;
                for mut batch in ana_telemetry::parse(&bytes, &station.code, &station.id, range)? {
                    station.describe(&mut batch);
                    store(request, collection, report, batch)?;
                }
            }
        }
    }
    Ok(())
}
fn conventional_codes(
    client: &reqwest::blocking::Client,
    portal: &PortalConfig,
    limiter: &mut RequestRateLimiter,
) -> Result<std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>> {
    let mut codes = std::collections::BTreeMap::new();
    let mut total = None;
    for page in 0..1000 {
        let url = format!(
            "https://www.snirh.gov.br/hidroweb/rest/api/dadosHistoricos?page={page}&size=100"
        );
        let bytes = fetch_public_authenticated_json(
            client,
            portal,
            "catalog",
            limiter,
            &url,
            4 * 1024 * 1024,
            "loading ANA conventional catalog",
        )?;
        let v: serde_json::Value = serde_json::from_slice(&bytes)?;
        total = Some(
            v["totalElements"]
                .as_u64()
                .context("missing ANA catalog total")?,
        );
        for row in v["content"]
            .as_array()
            .context("missing ANA catalog content")?
        {
            let id = &row["id"];
            let id = id
                .as_str()
                .map(str::to_owned)
                .or_else(|| id.as_u64().map(|n| n.to_string()))
                .context("invalid ANA station code")?;
            ensure!(
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
                "invalid ANA station code"
            );
            let mut metadata = std::collections::BTreeMap::new();
            for (source, name) in [
                ("nome", "name"),
                ("nomeMunicipio", "municipality"),
                ("nomeEstado", "uf"),
                ("latitude", "latitude"),
                ("longitude", "longitude"),
                ("altitude", "elevation_m"),
            ] {
                if let Some(value) = row.get(source).filter(|v| !v.is_null()) {
                    metadata.insert(
                        name.into(),
                        value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string()),
                    );
                }
            }
            ensure!(
                codes.insert(id, metadata).is_none(),
                "duplicate ANA catalog station"
            );
        }
        if v["last"]
            .as_bool()
            .context("missing ANA catalog last flag")?
        {
            break;
        }
    }
    ensure!(total == Some(codes.len() as u64), "incomplete ANA catalog");
    Ok(codes)
}

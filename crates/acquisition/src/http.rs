use std::time::Duration;
use std::{error::Error, io::Read};

use chrono::{DateTime, NaiveDate, Utc};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_RANGE, LOCATION, RANGE};
use reqwest::{StatusCode, Url};
use serde::Deserialize;

use crate::ForecastProvider;

const ANA: &str = "https://telemetriaws1.ana.gov.br/serviceana.asmx/DadosHidrometeorologicos";
const ECMWF: &str = "https://data.ecmwf.int/forecasts";
const NOAA: &str = "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl";
const MAX_GRIB: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
pub enum ProviderError {
    Unavailable(String),
    Invalid(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) | Self::Invalid(message) => f.write_str(message),
        }
    }
}

pub fn cycle_hours(provider: ForecastProvider) -> i64 {
    match provider {
        ForecastProvider::Ecmwf => 12,
        ForecastProvider::Noaa => 6,
    }
}

pub fn forecast_leads(provider: ForecastProvider) -> Vec<i64> {
    match provider {
        ForecastProvider::Ecmwf => (0..=144).step_by(3).chain((150..=360).step_by(6)).collect(),
        ForecastProvider::Noaa => (3..=240)
            .step_by(3)
            .chain((252..=384).step_by(12))
            .collect(),
    }
}

pub struct ProviderClient {
    client: Client,
    ana: String,
    ecmwf: String,
    noaa: String,
}

#[derive(Deserialize)]
struct IndexField<'a> {
    param: &'a str,
    levtype: &'a str,
    #[serde(rename = "_offset")]
    offset: u64,
    #[serde(rename = "_length")]
    length: u64,
}

impl ProviderClient {
    pub fn new() -> Result<Self, ProviderError> {
        Ok(Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(120))
                .user_agent("chua/0.1")
                .build()
                .map_err(|e| ProviderError::Invalid(e.to_string()))?,
            ana: ANA.into(),
            ecmwf: ECMWF.into(),
            noaa: NOAA.into(),
        })
    }

    pub fn with_ecmwf_endpoint(mut self, endpoint: String) -> Self {
        self.ecmwf = endpoint;
        self
    }

    pub fn with_ana_endpoint(mut self, endpoint: String) -> Self {
        self.ana = endpoint;
        self
    }

    pub fn ana(
        &self,
        station: &str,
        start: NaiveDate,
        end: NaiveDate,
        timeout: Duration,
    ) -> Result<Vec<u8>, ProviderError> {
        let query = [
            ("codEstacao", station.to_string()),
            ("dataInicio", start.format("%d/%m/%Y").to_string()),
            ("dataFim", end.format("%d/%m/%Y").to_string()),
        ];
        read_response(
            send(self.client.get(&self.ana).query(&query).timeout(timeout))?,
            MAX_GRIB,
        )
    }

    pub fn forecast(
        &self,
        provider: ForecastProvider,
        cycle: DateTime<Utc>,
        lead: i64,
        bbox: [f64; 4],
    ) -> Result<Vec<u8>, ProviderError> {
        let bytes = match provider {
            ForecastProvider::Ecmwf => self.ecmwf(cycle, lead)?,
            ForecastProvider::Noaa => self.noaa(cycle, lead, bbox)?,
        };
        if bytes.len() < 20 || &bytes[..4] != b"GRIB" || bytes[7] != 2 {
            return Err(ProviderError::Invalid(format!(
                "lead {lead}: expected GRIB2 response"
            )));
        }
        Ok(bytes)
    }

    fn ecmwf(&self, cycle: DateTime<Utc>, lead: i64) -> Result<Vec<u8>, ProviderError> {
        let base = format!(
            "{}/{}/{}z/ifs/0p25/oper/{}-{lead}h-oper-fc",
            self.ecmwf,
            cycle.format("%Y%m%d"),
            cycle.format("%H"),
            cycle.format("%Y%m%d%H0000")
        );
        let index = read_response(
            send(self.client.get(format!("{base}.index")))?,
            4 * 1024 * 1024,
        )?;
        let (start, length) = precipitation_range(&index)?;
        let end = start + length - 1;
        let response = send(
            self.client
                .get(format!("{base}.grib2"))
                .header(ACCEPT_ENCODING, "identity")
                .header(RANGE, format!("bytes={start}-{end}")),
        )?;
        let expected_range = format!("bytes {start}-{end}/");
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok());
        if response.status() != StatusCode::PARTIAL_CONTENT
            || range
                .and_then(|v| v.strip_prefix(&expected_range))
                .and_then(|total| total.parse::<u64>().ok())
                .is_none_or(|total| total <= end)
        {
            return Err(ProviderError::Invalid(
                "ECMWF response has an unexpected Content-Range".into(),
            ));
        }
        let bytes = read_response(response, length)?;
        if bytes.len() as u64 != length {
            return Err(ProviderError::Invalid(
                "ECMWF returned an incomplete byte range".into(),
            ));
        }
        Ok(bytes)
    }

    fn noaa(
        &self,
        cycle: DateTime<Utc>,
        lead: i64,
        bbox: [f64; 4],
    ) -> Result<Vec<u8>, ProviderError> {
        let [west, south, east, north] = bbox;
        let query = [
            (
                "file",
                format!("gfs.t{}z.pgrb2.0p25.f{lead:03}", cycle.format("%H")),
            ),
            ("dir", format!("/gfs.{}/atmos", cycle.format("%Y%m%d/%H"))),
            ("var_APCP", "on".into()),
            ("lev_surface", "on".into()),
            ("subregion", String::new()),
            ("leftlon", west.to_string()),
            ("rightlon", east.to_string()),
            ("bottomlat", south.to_string()),
            ("toplat", north.to_string()),
        ];
        read_response(send(self.client.get(&self.noaa).query(&query))?, MAX_GRIB)
    }
}

fn precipitation_range(index: &[u8]) -> Result<(u64, u64), ProviderError> {
    let text = std::str::from_utf8(index)
        .map_err(|_| ProviderError::Invalid("ECMWF index must be UTF-8".into()))?;
    let mut matched = None;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let field: IndexField<'_> = serde_json::from_str(line)
            .map_err(|e| ProviderError::Invalid(format!("invalid ECMWF index entry: {e}")))?;
        if field.param == "tp" && field.levtype == "sfc" {
            if matched.is_some()
                || !(20..=MAX_GRIB).contains(&field.length)
                || field.offset.checked_add(field.length).is_none()
            {
                return Err(ProviderError::Invalid(
                    "invalid or duplicate ECMWF precipitation range".into(),
                ));
            }
            matched = Some((field.offset, field.length));
        }
    }
    matched.ok_or_else(|| ProviderError::Invalid("ECMWF index has no surface tp field".into()))
}

fn send(request: RequestBuilder) -> Result<Response, ProviderError> {
    let response = request.send().map_err(|error| {
        let error = error.without_url();
        let mut detail = error.to_string();
        let mut cause = error.source();
        while let Some(error) = cause {
            detail.push_str(&format!(": {error}"));
            cause = error.source();
        }
        ProviderError::Unavailable(detail)
    })?;
    check_status(response)
}

fn check_status(response: Response) -> Result<Response, ProviderError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::REQUEST_TIMEOUT
    ) || status.is_server_error()
    {
        return Err(ProviderError::Unavailable(format!(
            "provider HTTP {status}"
        )));
    }
    let retry = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(|v| format!(" (Retry-After {v})"))
        .unwrap_or_default();
    Err(ProviderError::Invalid(format!(
        "provider HTTP {status}{retry}"
    )))
}

fn read_response(response: Response, limit: u64) -> Result<Vec<u8>, ProviderError> {
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProviderError::Unavailable(format!("provider response transfer: {e}")))?;
    if bytes.len() as u64 > limit {
        return Err(ProviderError::Invalid(
            "provider response exceeds expected size".into(),
        ));
    }
    Ok(bytes)
}

/// Standalone requests do not follow redirects automatically. IMERG handles
/// archive redirects separately from requests carrying a BNDMET API key.
pub struct SourceClient(Client);

impl SourceClient {
    pub fn new() -> Result<Self, ProviderError> {
        Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .user_agent("chua/0.1")
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map(Self)
            .map_err(|e| ProviderError::Invalid(e.to_string()))
    }

    pub fn bndmet(
        &self,
        key: &reqwest::header::HeaderValue,
        station: &str,
        product: &str,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<Vec<u8>, ProviderError> {
        let url =
            format!("https://api-bndmet.decea.mil.br/v1/estacoes/{station}/fenomenos/{product}");
        let query = [
            ("dataInicio", start.to_string()),
            ("dataFinal", end.to_string()),
        ];
        read_response(
            send(
                self.0
                    .get(url)
                    .query(&query)
                    .header("x-api-key", key.clone())
                    .header("accept", "application/json"),
            )?,
            8 * 1024 * 1024,
        )
    }

    pub fn ons(&self, month: NaiveDate) -> Result<Vec<u8>, ProviderError> {
        let url = format!(
            "https://ons-aws-prod-opendata.s3.amazonaws.com/dataset/dados_hidrologicos_ho/DADOS_HIDROLOGICOS_HO_{}.csv",
            month.format("%Y_%m")
        );
        read_response(send(self.0.get(url))?, 64 * 1024 * 1024)
    }

    pub fn imerg_catalog(&self, temporal: &str) -> Result<Vec<u8>, ProviderError> {
        let query = [
            ("collection_concept_id", "C2723758340-GES_DISC"),
            ("page_size", "2000"),
            ("temporal", temporal),
        ];
        read_response(
            send(
                self.0
                    .get("https://cmr.earthdata.nasa.gov/search/granules.json")
                    .query(&query),
            )?,
            16 * 1024 * 1024,
        )
    }

    pub fn imerg_granule(
        &self,
        url: &Url,
        token: &reqwest::header::HeaderValue,
    ) -> Result<Vec<u8>, ProviderError> {
        download_imerg(url, |target, send_token| {
            let mut request = self.0.get(target.clone());
            if send_token {
                request = request.header(AUTHORIZATION, token.clone());
            }
            request
                .send()
                .map_err(|error| ProviderError::Unavailable(error.without_url().to_string()))
        })
    }
}

const IMERG_ARCHIVE: &str = "data.gesdisc.earthdata.nasa.gov";
const IMERG_CDN: &str = "d2b3c3wh8s6en5.cloudfront.net";

fn imerg_host(url: &Url) -> Option<&str> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.host_str()
}

fn download_imerg(
    source: &Url,
    mut get: impl FnMut(&Url, bool) -> Result<Response, ProviderError>,
) -> Result<Vec<u8>, ProviderError> {
    if imerg_host(source) != Some(IMERG_ARCHIVE) {
        return Err(ProviderError::Invalid(
            "unexpected IMERG archive URL".into(),
        ));
    }
    let mut target = source.clone();
    for _ in 0..=5 {
        let response = get(&target, target.origin() == source.origin())?;
        if !matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            return read_response(check_status(response)?, 64 * 1024 * 1024);
        }
        target = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| target.join(location).ok())
            .ok_or_else(|| ProviderError::Invalid("invalid IMERG redirect location".into()))?;
        match imerg_host(&target) {
            Some(IMERG_ARCHIVE | IMERG_CDN) => (),
            Some("urs.earthdata.nasa.gov") => return Err(ProviderError::Invalid(
                "GES DISC redirected to Earthdata Login; check the user token and GES DISC access"
                    .into(),
            )),
            _ => {
                return Err(ProviderError::Invalid(
                    "unexpected IMERG redirect destination".into(),
                ));
            }
        }
    }
    Err(ProviderError::Invalid("too many IMERG redirects".into()))
}

impl std::error::Error for ProviderError {}

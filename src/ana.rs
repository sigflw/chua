use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Datelike, NaiveDate, Utc};
use csv::{ReaderBuilder, StringRecord};
use encoding_rs::WINDOWS_1252;
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header::{self, HeaderValue},
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::Connection;
use serde::Serialize;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::db::{self, CheckedCoverage, Coverage, ImportCounts, StagedObservation, Station};

const PROVIDER: &str = "ana";
const STATION_TYPE: &str = "conventional";
const RAIN_PRODUCT: &str = "hidroweb-conventional-chuvas-csv";
const CLIMATE_PRODUCT: &str = "hidroweb-conventional-clima-csv";
const STAGE_PRODUCT: &str = "hidroweb-conventional-cotas-csv";
const DISCHARGE_PRODUCT: &str = "hidroweb-conventional-vazoes-csv";
const SUMMARY_PRODUCT: &str = "hidroweb-conventional-resumo-descarga-csv";
const SEDIMENT_PRODUCT: &str = "hidroweb-conventional-sedimentos-csv";
const WATER_QUALITY_PRODUCT: &str = "hidroweb-conventional-qualidade-agua-csv";
const ARCHIVE_PRODUCT: &str = "hidroweb-conventional-station-csv-archive";
const PORTAL: &str = "https://www.snirh.gov.br/hidroweb/";
const API: &str = "https://www.snirh.gov.br/hidroweb/rest/api/";
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 32;
const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const STAGE_BATCH_ROWS: usize = 1_000;
const CATALOG_PAGE_SIZE: usize = 100;
const MAX_CATALOG_STATIONS: usize = 100_000;
const MAX_CATALOG_PAGES: usize = 1_000;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

const SUMMARY_FIELDS: &[(&str, &str)] = &[
    ("Cota", "cm"),
    ("Vazao", "m3/s"),
    ("AreaMolhada", "m2"),
    ("Largura", "m"),
    ("VelMedia", "m/s"),
    ("Profundidade", "m"),
];
const SEDIMENT_FIELDS: &[(&str, &str)] = &[
    ("Cota", "cm"),
    ("Vazao", "m3/s"),
    ("AreaMolhada", "m2"),
    ("Largura", "m"),
    ("VelMedia", "m/s"),
    ("ConcentracaoMatSuspensao", "ppm (mg/L)"),
    ("CotaDeMedicao", "cm"),
    ("TemperaturaDaAgua", "°C"),
    ("ConcentracaoDaAmostraExtra", "ppm (mg/L)"),
    ("CondutividadeEletrica", "uS/cm at 20°C"),
];
const WATER_QUALITY_FIELDS: &[&str] = &[
    "TempAr",
    "TempAmostra",
    "pH",
    "Cor",
    "Turbidez",
    "CondutividadeEletrica",
    "DurezaTotal",
    "Dureza",
    "DQO",
    "DBO",
    "OD",
    "SolTotais",
    "SolFixos",
    "SolVolateis",
    "SolSuspensaoTotais",
    "SolSuspensaoFixos",
    "SolSuspensaoVolateis",
    "SolDissolvidosTotais",
    "SolDissolvidosFixos",
    "SolDissolvidosVolateis",
    "SolSedimentaveis",
    "Detergentes",
    "AlcalinidadeCO3",
    "AlcalinidadeHCO3",
    "AlcalinidadeOH",
    "Cloretos",
    "Sulfatos",
    "Sulfetos",
    "Fluoretos",
    "FosfatoTotal",
    "Cianetos",
    "NitrogenioTotal",
    "AmoniaNaoIonizavel",
    "NitrogenioAmoniacal",
    "Nitratos",
    "Nitritos",
    "CompostosOrganoclorados",
    "CompostosOrganofosforados",
    "Aluminio",
    "Arsenio",
    "Cadmio",
    "Chumbo",
    "Cobre",
    "CromoTrivalente",
    "CromoHexavalente",
    "Manganes",
    "Mercurio",
    "Niquel",
    "Zinco",
    "IndiceFenois",
    "ColiformesTotais",
    "ColiformesFecais",
    "CloroResidual",
    "Bario",
    "Berilio",
    "Boro",
    "Cobalto",
    "Estanho",
    "Litio",
    "Prata",
    "Selenio",
    "UranioTotal",
    "Vanadio",
    "Benzeno",
    "BenzoAPireno",
    "n11Dicloroeteno",
    "n12Dicloroetano",
    "Pentaclorofenol",
    "Tetracloroeteno",
    "Tricloroeteno",
    "TetracloretoCarbono",
    "n246Triclorofenol",
    "Aldrin",
    "Clordano",
    "DDT",
    "Dieldrin",
    "Endrin",
    "Endossulfan",
    "EpoxidoHeptacloro",
    "Heptacloro",
    "Lindano",
    "Metoxicloro",
    "DodecacloroNonacloro",
    "BifenilasPolicloradas",
    "Toxafeno",
    "Demeton",
    "Gution",
    "Malation",
    "Paration",
    "Carbaril",
    "Acido24Diclorofenoxiacetico",
    "n245TP",
    "n245T",
    "BHC",
    "Ethion",
    "DySystonDisulfton",
    "Phosdrin",
    "DDEPP",
    "AzinfosEtil",
    "Diazinon",
    "EstreptococosFecais",
    "Salmonelas",
    "Colifagos",
    "BacteriasHeterotroficas",
    "Protozoarios",
    "Fungos",
    "Algas",
    "ContagemBacteriasPlaca",
    "Clorofila",
    "OleosGraxas",
    "AlcalinidadeTotal",
    "CarbonoOrganicoTotal",
    "Hidrocarbonetos",
    "OrtofosfatoTotal",
    "CromoTotal",
    "MetilParation",
    "NitrogenioOrganico",
    "SodioTotal",
    "MagnesioTotal",
    "SilicaDissolvida",
    "PotassioTotal",
    "CalcioTotal",
    "FerroTotal",
    "DescargaLiquida",
    "FosforoTotal",
    "BismutoTotal",
    "Acidez",
    "NitrogenioTotalKJELDAHL",
    "NitrogenioAlbuminoide",
    "Transparencia",
    "EnteroBacteriasPatogenicas",
    "ZooplanctonTotal",
    "Amoniaco",
    "IQA",
    "ColiformesTermotolerantes",
    "Escherichia",
    "Aluminiodissolvido",
    "Borodissolvido",
    "Cianetolivre",
    "Cobredissolvido",
    "CondutividadeEspecifica",
    "Densidadecianobacterias",
    "Durezamagnesio",
    "FerroDissolvido",
    "FitoplanctonQuantitativo",
    "ODsaturacao",
    "ParametroProfundidade",
];

#[derive(Clone, Debug, Serialize)]
pub struct FetchResults {
    pub end: String,
    pub stations: usize,
    pub variables: Vec<String>,
    pub artifacts: Vec<String>,
    pub counts: ImportCounts,
    pub warnings: Vec<String>,
    pub failures: Vec<String>,
}

#[derive(Clone, Copy)]
enum StartSpec {
    Latest,
    Date(NaiveDate),
}

#[derive(Clone)]
struct VariableInfo {
    code: String,
    unit: String,
    interval: String,
    statistic: String,
    description: String,
    product: String,
    time_basis: String,
    source_column: String,
}

#[derive(Default)]
struct Range {
    first: Option<String>,
    last: Option<String>,
    rows: u64,
}

#[derive(Default)]
struct StreamCoverage {
    requested_rows: u64,
    available_through: Option<String>,
}

#[derive(Default)]
struct ParseSummary {
    counts: ImportCounts,
    coverage: HashMap<i64, Range>,
    checked: HashMap<i64, (String, String)>,
    actual_start: Option<String>,
    actual_end: Option<String>,
    resolved_starts: BTreeMap<String, String>,
    streams: BTreeMap<String, StreamCoverage>,
    variables: BTreeSet<String>,
    warnings: Vec<String>,
    invalid_calendar_daily_values: BTreeMap<String, u64>,
    unverified_measurement_units: BTreeSet<String>,
    ambiguous_source_cells: BTreeMap<String, u64>,
}

#[derive(Clone)]
struct ClimateParameter {
    description: String,
    unit: String,
}

struct SourceMetadata {
    consistency: HashMap<String, String>,
    measurement_types: HashMap<String, String>,
    stage_measurement_types: HashMap<String, String>,
    discharge_methods: HashMap<String, String>,
    daily_modes: HashMap<String, String>,
    statuses: HashMap<String, String>,
    climate_parameters: HashMap<String, ClimateParameter>,
    measurement_methods: HashMap<String, String>,
    horizontal_positions: HashMap<String, String>,
    vertical_positions: HashMap<String, String>,
    rain_during_sampling: HashMap<String, String>,
}

struct PortalConfig {
    signing_key: Vec<u8>,
    issuer: String,
    permissions: Vec<String>,
}

#[derive(Default)]
struct RequestRateLimiter {
    last_start: Option<Instant>,
}

impl RequestRateLimiter {
    fn wait(&mut self) {
        if let Some(last) = self.last_start {
            let elapsed = last.elapsed();
            if elapsed < Duration::from_secs(1) {
                thread::sleep(Duration::from_secs(1) - elapsed);
            }
        }
        self.last_start = Some(Instant::now());
    }
}

#[derive(Debug)]
struct BoundedBodyError {
    bytes_read: u64,
    message: &'static str,
}

impl std::fmt::Display for BoundedBodyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for BoundedBodyError {}

impl BoundedBodyError {
    fn retryable(&self) -> bool {
        matches!(
            self.message,
            "response body read failed" | "response ended before its declared content length"
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_fetch(
    connection: &mut Connection,
    request_id: &str,
    stations_arg: &str,
    mode: &str,
    start_arg: &str,
    end_arg: &str,
    variables_arg: &str,
    downloads_dir: &Path,
) -> Result<FetchResults> {
    ensure!(
        mode.eq_ignore_ascii_case("historical") || mode.eq_ignore_ascii_case("incremental"),
        "--mode must be historical or incremental"
    );
    let selected_stations = parse_stations(stations_arg)?;
    let all_stations = selected_stations.is_none();
    let start_spec = parse_start(start_arg)?;
    let today = Utc::now().date_naive();
    let end = if end_arg.eq_ignore_ascii_case("now") {
        today
    } else {
        NaiveDate::parse_from_str(end_arg, "%Y-%m-%d")
            .with_context(|| format!("invalid --end date {end_arg:?}; use YYYY-MM-DD or now"))?
    };
    ensure!(
        end <= today,
        "--end resolves to {end}, after the current UTC date {today}"
    );
    let variable_filter = parse_variables(variables_arg)?;
    if let Some(filter) = &variable_filter {
        validate_variable_filter(filter)?;
    }
    if let StartSpec::Date(start) = start_spec {
        ensure!(start <= end, "resolved start {start} is after end {end}");
    }

    db::register_provider(
        connection,
        PROVIDER,
        "Agência Nacional de Águas e Saneamento Básico",
        "https://www.gov.br/ana/",
    )?;
    let client = portal_client()?;
    let mut limiter = RequestRateLimiter::default();
    let portal = PortalConfig::load(connection, &client, request_id, &mut limiter)?;
    let (stations, station_metadata) = match selected_stations {
        Some(stations) => (stations, HashMap::new()),
        None => {
            let catalog =
                catalog_stations(connection, &client, &portal, request_id, &mut limiter, API)?;
            let metadata = catalog
                .iter()
                .cloned()
                .map(|station| (station.code.clone(), station))
                .collect();
            let stations = catalog.into_iter().map(|station| station.code).collect();
            (stations, metadata)
        }
    };
    fs::create_dir_all(downloads_dir)
        .with_context(|| format!("creating download directory {}", downloads_dir.display()))?;

    let mut counts = ImportCounts::default();
    let mut variables = BTreeSet::new();
    let mut warnings = Vec::new();
    cleanup_failed_downloads(connection, request_id, downloads_dir, &mut warnings)?;
    let mut artifacts = Vec::new();
    let mut all_resolved = BTreeMap::new();
    let mut failures = Vec::new();

    for station_code in &stations {
        let artifact = match download_station(
            connection,
            &client,
            &portal,
            request_id,
            station_code,
            start_arg,
            &end.format("%Y-%m-%d").to_string(),
            downloads_dir,
            &mut limiter,
        ) {
            Ok(artifact) => artifact,
            Err(error) if all_stations => {
                failures.push(format!("{station_code}: {error:#}"));
                continue;
            }
            Err(error) => return Err(error),
        };
        db::clear_staging(connection)?;
        db::mark_manifest_importing(connection, artifact.manifest_id)?;

        let parsed = match parse_archive(
            connection,
            &artifact.path,
            artifact.size,
            request_id,
            station_code,
            station_metadata.get(station_code),
            start_spec,
            end,
            variable_filter.as_ref(),
        ) {
            Ok(parsed) => parsed,
            Err(error) => {
                db::update_manifest_parse_failure(
                    connection,
                    artifact.manifest_id,
                    &ImportCounts::default(),
                    &format!("{error:#}"),
                )?;
                remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
                if all_stations {
                    db::clear_staging(connection)?;
                    failures.push(format!("{station_code}: {error:#}"));
                    continue;
                }
                return Err(error).with_context(|| format!("parsing ANA station {station_code}"));
            }
        };
        for (key, value) in &parsed.resolved_starts {
            all_resolved.insert(key.clone(), value.clone());
        }
        warnings.extend(station_warnings(
            station_code,
            mode,
            start_spec,
            end,
            &parsed,
        ));
        variables.extend(parsed.variables.iter().cloned());
        warnings.extend(parsed.warnings.iter().cloned());
        let warning_list = serde_json::to_string(&warnings)?;
        db::update_resolution(
            connection,
            request_id,
            &serde_json::to_string(&all_resolved)?,
            &end.format("%Y-%m-%d").to_string(),
            &warning_list,
        )?;
        let coverage = parsed
            .coverage
            .into_iter()
            .filter_map(|(series_id, range)| {
                Some(Coverage {
                    series_id,
                    first_at: range.first?,
                    last_at: range.last?,
                    rows: range.rows,
                })
            })
            .collect::<Vec<_>>();
        let checked = parsed
            .checked
            .into_iter()
            .map(
                |(series_id, (requested_start, checked_through))| CheckedCoverage {
                    series_id,
                    requested_start,
                    checked_through,
                },
            )
            .collect::<Vec<_>>();
        let mut station_counts = parsed.counts;
        station_counts.fetched_bytes = artifact.size;
        let applied = match db::apply_staged_import(
            connection,
            request_id,
            artifact.manifest_id,
            &station_counts,
            &coverage,
            &checked,
            parsed.actual_start.as_deref(),
            parsed.actual_end.as_deref(),
        ) {
            Ok(applied) => applied,
            Err(error) => {
                db::update_manifest_parse_failure(
                    connection,
                    artifact.manifest_id,
                    &station_counts,
                    &format!("{error:#}"),
                )?;
                remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
                return Err(error).context("committing ANA observations and synchronization state");
            }
        };
        add_counts(&mut counts, &applied);
        artifacts.push(station_code.clone());
        remove_downloaded_archive(&artifact.path, station_code, &mut warnings);
    }

    if let Some(filter) = variable_filter {
        for missing in filter
            .iter()
            .filter(|variable| !variables.contains(*variable))
        {
            warnings.push(format!(
                "requested ANA variable {missing} was not present in the selected station exports"
            ));
        }
    }
    let mut variables = variables.into_iter().collect::<Vec<_>>();
    variables.sort();
    warnings.sort();
    warnings.dedup();
    failures.sort();
    Ok(FetchResults {
        stations: artifacts.len(),
        end: end.format("%Y-%m-%d").to_string(),
        variables,
        artifacts,
        counts,
        warnings,
        failures,
    })
}

struct DownloadedStation {
    manifest_id: i64,
    path: PathBuf,
    size: u64,
}

fn remove_downloaded_archive(path: &Path, station_code: &str, warnings: &mut Vec<String>) {
    if let Err(error) = fs::remove_file(path) {
        warnings.push(format!(
            "could not remove temporary ANA archive for station {station_code}: {error}"
        ));
    }
}

fn cleanup_failed_downloads(
    connection: &Connection,
    request_id: &str,
    downloads_dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let owned_directory = fs::canonicalize(downloads_dir).with_context(|| {
        format!(
            "resolving ANA download directory {}",
            downloads_dir.display()
        )
    })?;
    let mut statement = connection.prepare(
        "SELECT local_path FROM manifest
         WHERE provider=?1 AND product=?2 AND status='failed' AND request_id<>?3",
    )?;
    let paths = statement
        .query_map([PROVIDER, ARCHIVE_PRODUCT, request_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for stored_path in paths {
        let path = PathBuf::from(stored_path);
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let parent = path
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok());
        if parent.as_deref() != Some(owned_directory.as_path())
            || !name.starts_with("ana-")
            || !name.ends_with(".zip")
        {
            continue;
        }
        let mut partial_name = name.to_owned();
        partial_name.push_str(".part");
        for stale_path in [path, owned_directory.join(partial_name)] {
            match fs::remove_file(stale_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => warnings.push(
                    "could not remove a temporary ANA archive from an earlier failed request"
                        .to_owned(),
                ),
            }
        }
    }
    Ok(())
}

fn parse_stations(value: &str) -> Result<Option<Vec<String>>> {
    if value.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let mut stations = Vec::new();
    let mut seen = HashSet::new();
    for station in value.split(',').map(str::trim) {
        ensure!(
            !station.is_empty()
                && station.len() <= 20
                && station.bytes().all(|byte| byte.is_ascii_digit()),
            "ANA station codes must be comma-separated numeric codes"
        );
        ensure!(
            seen.insert(station.to_owned()),
            "duplicate ANA station code {station}"
        );
        stations.push(station.to_owned());
    }
    ensure!(
        !stations.is_empty(),
        "at least one ANA station code is required"
    );
    Ok(Some(stations))
}

fn parse_start(value: &str) -> Result<StartSpec> {
    if value.eq_ignore_ascii_case("latest") {
        Ok(StartSpec::Latest)
    } else {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(StartSpec::Date)
            .with_context(|| format!("invalid --start date {value:?}; use YYYY-MM-DD or latest"))
    }
}

fn parse_variables(value: &str) -> Result<Option<HashSet<String>>> {
    if value.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let mut variables = HashSet::new();
    for variable in value.split(',').map(str::trim) {
        ensure!(
            !variable.is_empty()
                && variable
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
            "ANA variables must be comma-separated canonical variable codes or all"
        );
        ensure!(
            variables.insert(variable.to_owned()),
            "duplicate ANA variable {variable}"
        );
    }
    ensure!(
        !variables.is_empty(),
        "at least one ANA variable is required"
    );
    Ok(Some(variables))
}

fn portal_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Mozilla/5.0 (compatible; ana-observations/0.1)")
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()?)
}

impl PortalConfig {
    fn load(
        connection: &Connection,
        client: &Client,
        request_id: &str,
        limiter: &mut RequestRateLimiter,
    ) -> Result<Self> {
        let page = fetch_public_text(
            connection,
            client,
            request_id,
            limiter,
            PORTAL,
            4 * 1024 * 1024,
            "loading ANA's public HidroWeb frontend",
        )?;
        let text = String::from_utf8_lossy(&page);
        let scripts = script_urls(&text);
        ensure!(
            !scripts.is_empty(),
            "ANA public frontend did not expose JavaScript bundles; signing configuration is unavailable"
        );
        let mut config = None;
        let mut failures = 0;
        let mut parse_failure = None;
        for script_url in scripts.into_iter().take(12) {
            let bytes = match fetch_public_text(
                connection,
                client,
                request_id,
                limiter,
                &script_url,
                16 * 1024 * 1024,
                "loading ANA's public HidroWeb frontend",
            ) {
                Ok(bytes) => bytes,
                Err(_) => {
                    failures += 1;
                    continue;
                }
            };
            let source = String::from_utf8_lossy(&bytes);
            if source.contains("TOKENSECRETKEY") {
                match Self::from_source(&source) {
                    Ok(value) => {
                        config = Some(value);
                        break;
                    }
                    Err(error) => parse_failure = Some(format!("{error:#}")),
                }
            }
        }
        config.ok_or_else(|| {
            let reason = if let Some(reason) = parse_failure {
                format!("ANA public frontend runtime configuration could not be parsed: {reason}")
            } else if failures > 0 {
                "ANA public frontend did not expose a usable runtime signing configuration"
                    .to_owned()
            } else {
                "ANA public frontend signing configuration changed or is unavailable".to_owned()
            };
            anyhow::anyhow!(reason)
        })
    }

    fn from_source(source: &str) -> Result<Self> {
        ensure!(
            source.contains("HidroWeb-Front") && source.contains("geraToken"),
            "ANA public frontend request-token helper changed or is unavailable"
        );
        let signing_key = find_assignment_string(source, "TOKENSECRETKEY")
            .context("ANA public frontend signing configuration is missing")?;
        let issuer = find_property_string(source, "iss")
            .context("ANA public frontend issuer is unavailable")?;
        let permissions = find_property_array(source, "permissions")
            .context("ANA public frontend permissions are unavailable")?;
        ensure!(
            !signing_key.is_empty(),
            "ANA signing configuration is empty"
        );
        ensure!(!issuer.is_empty(), "ANA issuer configuration is empty");
        ensure!(
            !permissions.is_empty(),
            "ANA permission configuration is empty"
        );
        Ok(Self {
            signing_key: signing_key.into_bytes(),
            issuer,
            permissions,
        })
    }

    fn authorization(&self) -> Result<String> {
        let random = SystemRandom::new();
        let mut bytes = [0_u8; 4];
        random
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("generating an ANA public request token failed"))?;
        let payload = serde_json::json!({
            "sub": (u32::from_be_bytes(bytes) % 1_000_000).to_string(),
            "iss": self.issuer,
            "permissions": self.permissions,
            "exp": Utc::now().timestamp() + 60
        });
        let header = serde_json::json!({"alg": "HS256", "typ": "JWT"});
        let unsigned = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?)
        );
        let signing_key = hmac::Key::new(hmac::HMAC_SHA256, &self.signing_key);
        let signature = hmac::sign(&signing_key, unsigned.as_bytes());
        let jwt = format!(
            "{}.{}",
            unsigned,
            URL_SAFE_NO_PAD.encode(signature.as_ref())
        );
        Ok(format!("Bearer {jwt}"))
    }
}

fn fetch_public_text(
    connection: &Connection,
    client: &Client,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    url: &str,
    limit: usize,
    context: &str,
) -> Result<Vec<u8>> {
    for attempt_number in 1..=3 {
        limiter.wait();
        let attempt =
            db::begin_unlinked_attempt(connection, request_id, "GET", url, attempt_number)?;
        let response = match client.get(url).send() {
            Ok(response) => response,
            Err(_) => {
                db::finish_attempt(connection, attempt, None, Some("transport error"), 0)?;
                if attempt_number < 3 {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!("{context} failed: public endpoint transport error")
            }
        };
        let status = response.status();
        if is_transient_status(status) {
            let message = format!("transient HTTP status {}", status.as_u16());
            let delay = retry_after(&response)
                .unwrap_or_else(|| Duration::from_secs(attempt_number as u64));
            db::finish_attempt(
                connection,
                attempt,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            if attempt_number < 3 {
                ensure!(
                    delay <= MAX_RETRY_AFTER,
                    "{context} requested Retry-After longer than five minutes; not retrying"
                );
                thread::sleep(delay);
                continue;
            }
            bail!("{context} failed: {message}")
        }
        if !status.is_success() {
            db::finish_attempt(
                connection,
                attempt,
                Some(status.as_u16()),
                Some("HTTP response was not successful"),
                0,
            )?;
            bail!("{context} failed with HTTP status {}", status.as_u16());
        }
        let bytes = match read_bounded_response(response, limit as u64) {
            Ok(bytes) => bytes,
            Err(error) => {
                db::finish_attempt(
                    connection,
                    attempt,
                    Some(status.as_u16()),
                    Some(error.message),
                    error.bytes_read,
                )?;
                if attempt_number < 3 && error.retryable() {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!(
                    "{context} failed: public response exceeded its size limit or could not be read"
                )
            }
        };
        db::finish_attempt(
            connection,
            attempt,
            Some(status.as_u16()),
            None,
            bytes.len() as u64,
        )?;
        return Ok(bytes);
    }
    unreachable!("the bounded ANA public GET loop always returns or fails")
}

#[allow(clippy::too_many_arguments)]
fn fetch_public_authenticated_json(
    connection: &Connection,
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    url: &str,
    limit: u64,
    context: &str,
) -> Result<Vec<u8>> {
    for attempt_number in 1..=3 {
        limiter.wait();
        let attempt =
            db::begin_unlinked_attempt(connection, request_id, "GET", url, attempt_number)?;
        let authorization = portal.authorization()?;
        let response = match client
            .get(url)
            .header(
                header::AUTHORIZATION,
                HeaderValue::from_str(&authorization)?,
            )
            .header("HidroWeb-Front", HeaderValue::from_str(&authorization)?)
            .header(header::CONTENT_TYPE, "application/json")
            .send()
        {
            Ok(response) => response,
            Err(_) => {
                db::finish_attempt(connection, attempt, None, Some("transport error"), 0)?;
                if attempt_number < 3 {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!("{context} failed: public endpoint transport error")
            }
        };
        let status = response.status();
        if is_transient_status(status) {
            let message = format!("transient HTTP status {}", status.as_u16());
            let delay = retry_after(&response)
                .unwrap_or_else(|| Duration::from_secs(attempt_number as u64));
            db::finish_attempt(
                connection,
                attempt,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            if attempt_number < 3 {
                ensure!(
                    delay <= MAX_RETRY_AFTER,
                    "{context} requested Retry-After longer than five minutes; not retrying"
                );
                thread::sleep(delay);
                continue;
            }
            bail!("{context} failed: {message}")
        }
        if !status.is_success() {
            db::finish_attempt(
                connection,
                attempt,
                Some(status.as_u16()),
                Some("HTTP response was not successful"),
                0,
            )?;
            bail!("{context} failed with HTTP status {}", status.as_u16());
        }
        let body = match read_bounded_response(response, limit) {
            Ok(body) => body,
            Err(error) => {
                db::finish_attempt(
                    connection,
                    attempt,
                    Some(status.as_u16()),
                    Some(error.message),
                    error.bytes_read,
                )?;
                if attempt_number < 3 && error.retryable() {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                bail!(
                    "{context} failed: public response exceeded its size limit or could not be read"
                )
            }
        };
        db::finish_attempt(
            connection,
            attempt,
            Some(status.as_u16()),
            None,
            body.len() as u64,
        )?;
        return Ok(body);
    }
    unreachable!("the bounded ANA public authenticated GET loop always returns or fails")
}

fn catalog_stations(
    connection: &Connection,
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    limiter: &mut RequestRateLimiter,
    api: &str,
) -> Result<Vec<Station>> {
    let mut stations = Vec::new();
    let mut seen = HashSet::new();
    let mut expected_total = None;
    let mut expected_pages = None;
    for page in 0..MAX_CATALOG_PAGES {
        let url = format!("{api}dadosHistoricos?page={page}&size={CATALOG_PAGE_SIZE}");
        let body = fetch_public_authenticated_json(
            connection,
            client,
            portal,
            request_id,
            limiter,
            &url,
            4 * 1024 * 1024,
            "loading ANA's public conventional-station catalog",
        )?;
        let value: serde_json::Value = serde_json::from_slice(&body)
            .context("ANA public station catalog returned invalid JSON")?;
        let object = value
            .as_object()
            .context("ANA public station catalog response is not a paginated object")?;
        let content = object
            .get("content")
            .and_then(serde_json::Value::as_array)
            .context("ANA public station catalog page has no content array")?;
        let number = object
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page number is missing")?;
        let size = object
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page size is missing")?;
        let number_of_elements = object
            .get("numberOfElements")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog page element count is missing")?;
        let total = object
            .get("totalElements")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog total element count is missing")?;
        let total_pages = object
            .get("totalPages")
            .and_then(serde_json::Value::as_u64)
            .context("ANA public station catalog total page count is missing")?;
        let last = object
            .get("last")
            .and_then(serde_json::Value::as_bool)
            .context("ANA public station catalog last-page flag is missing")?;
        ensure!(
            number == page as u64,
            "ANA public station catalog returned an unexpected page number"
        );
        ensure!(
            size == CATALOG_PAGE_SIZE as u64,
            "ANA public station catalog changed its page size"
        );
        ensure!(
            content.len() as u64 == number_of_elements,
            "ANA public station catalog page count does not match its content"
        );
        ensure!(
            total <= MAX_CATALOG_STATIONS as u64,
            "ANA public station catalog exceeds the configured station-count limit"
        );
        let expected_page_count = total.div_ceil(CATALOG_PAGE_SIZE as u64);
        ensure!(
            total_pages == expected_page_count && total_pages <= MAX_CATALOG_PAGES as u64,
            "ANA public station catalog page count is inconsistent or exceeds its limit"
        );
        ensure!(
            last == (page as u64 + 1 == total_pages),
            "ANA public station catalog last-page flag is inconsistent"
        );
        if let Some(expected) = expected_total {
            ensure!(
                expected == total,
                "ANA public station catalog changed while pages were being read"
            );
        }
        if let Some(expected) = expected_pages {
            ensure!(
                expected == total_pages,
                "ANA public station catalog page count changed while pages were being read"
            );
        }
        expected_total = Some(total);
        expected_pages = Some(total_pages);
        for entry in content {
            let object = entry
                .as_object()
                .context("ANA public station catalog item is not an object")?;
            let identifier = object
                .get("id")
                .context("ANA public station catalog item has no station id")?;
            let station = identifier
                .as_str()
                .map(str::to_owned)
                .or_else(|| identifier.as_u64().map(|number| number.to_string()))
                .context("ANA public station catalog id is not a string or integer")?;
            ensure!(
                !station.is_empty()
                    && station.len() <= 20
                    && station.bytes().all(|byte| byte.is_ascii_digit()),
                "ANA public station catalog contains an invalid station id"
            );
            ensure!(
                seen.insert(station.clone()),
                "ANA public station catalog contains a duplicate station id"
            );
            stations.push(Station {
                code: station,
                name: catalog_text(object.get("nome")),
                region: catalog_text(object.get("nomeMunicipio")),
                uf: catalog_text(object.get("nomeEstado"))
                    .and_then(|name| state_abbreviation(&name)),
                latitude: catalog_number(object.get("latitude")),
                longitude: catalog_number(object.get("longitude")),
                elevation_m: catalog_number(object.get("altitude")),
                founded_on: None,
            });
        }
        if last {
            break;
        }
    }
    ensure!(
        expected_total.is_some_and(|expected| stations.len() as u64 == expected),
        "ANA public station catalog ended before all declared stations were read"
    );
    ensure!(!stations.is_empty(), "ANA public station catalog is empty");
    Ok(stations)
}

fn catalog_text(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn catalog_number(value: Option<&serde_json::Value>) -> Option<f64> {
    let number = value.and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
    })?;
    number.is_finite().then_some(number)
}

fn state_abbreviation(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Some(trimmed.to_ascii_uppercase());
    }
    let abbreviation = match trimmed.to_ascii_lowercase().as_str() {
        "acre" => "AC",
        "alagoas" => "AL",
        "amapá" | "amapa" => "AP",
        "amazonas" => "AM",
        "bahia" => "BA",
        "ceará" | "ceara" => "CE",
        "distrito federal" => "DF",
        "espírito santo" | "espirito santo" => "ES",
        "goiás" | "goias" => "GO",
        "maranhão" | "maranhao" => "MA",
        "mato grosso" => "MT",
        "mato grosso do sul" => "MS",
        "minas gerais" => "MG",
        "pará" | "para" => "PA",
        "paraíba" | "paraiba" => "PB",
        "paraná" | "parana" => "PR",
        "pernambuco" => "PE",
        "piauí" | "piaui" => "PI",
        "rio de janeiro" => "RJ",
        "rio grande do norte" => "RN",
        "rio grande do sul" => "RS",
        "rondônia" | "rondonia" => "RO",
        "roraima" => "RR",
        "santa catarina" => "SC",
        "são paulo" | "sao paulo" => "SP",
        "sergipe" => "SE",
        "tocantins" => "TO",
        _ => return None,
    };
    Some(abbreviation.to_owned())
}

fn script_urls(html: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = html;
    while let Some(script_start) = rest.find("<script") {
        rest = &rest[script_start..];
        let Some(script_end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..script_end];
        if let Some(src_at) = tag.find("src=") {
            let value = tag[src_at + 4..].trim_start();
            let quote = value.chars().next().unwrap_or(' ');
            if (quote == '"' || quote == '\'')
                && let Some(end) = value[1..].find(quote)
            {
                let path = &value[1..1 + end];
                if path.ends_with(".js") || path.contains(".js?") {
                    let url = if path.starts_with("https://") || path.starts_with("http://") {
                        path.to_owned()
                    } else if path.starts_with('/') {
                        format!("https://www.snirh.gov.br{path}")
                    } else {
                        format!("{PORTAL}{path}")
                    };
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
            }
        }
        rest = &rest[script_end + 1..];
    }
    urls
}

fn find_assignment_string(source: &str, name: &str) -> Option<String> {
    for (position, _) in source.match_indices(name) {
        let rest = source[position + name.len()..].trim_start();
        if let Some(value) = rest.strip_prefix('=')
            && let Some((parsed, _)) = parse_js_string(value.trim_start())
        {
            return Some(parsed);
        }
        if let Some(value) = rest.strip_prefix(':')
            && let Some((parsed, _)) = parse_js_string(value.trim_start())
        {
            return Some(parsed);
        }
    }
    None
}

fn find_property_string(source: &str, name: &str) -> Option<String> {
    for (position, _) in source.match_indices(name) {
        if position > 0 && source.as_bytes()[position - 1].is_ascii_alphanumeric() {
            continue;
        }
        let rest = source[position + name.len()..].trim_start();
        if let Some(value) = rest.strip_prefix(':')
            && let Some((parsed, _)) = parse_js_string(value.trim_start())
        {
            return Some(parsed);
        }
    }
    None
}

fn find_property_array(source: &str, name: &str) -> Option<Vec<String>> {
    for (position, _) in source.match_indices(name) {
        if position > 0 && source.as_bytes()[position - 1].is_ascii_alphanumeric() {
            continue;
        }
        let rest = source[position + name.len()..].trim_start();
        let Some(after_colon) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(array) = after_colon.trim_start().strip_prefix('[') else {
            continue;
        };
        let mut values = Vec::new();
        let mut remaining = array.trim_start();
        while let Some((value, consumed)) = parse_js_string(remaining) {
            values.push(value);
            remaining = remaining[consumed..].trim_start();
            if let Some(tail) = remaining.strip_prefix(',') {
                remaining = tail.trim_start();
                continue;
            }
            if remaining.starts_with(']') && !values.is_empty() {
                return Some(values);
            }
            break;
        }
    }
    None
}

fn parse_js_string(value: &str) -> Option<(String, usize)> {
    let quote = value.as_bytes().first().copied()?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let mut output = String::new();
    let mut index = 1;
    let bytes = value.as_bytes();
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == quote {
            return Some((output, index + 1));
        }
        if byte != b'\\' {
            let ch = value[index..].chars().next()?;
            output.push(ch);
            index += ch.len_utf8();
            continue;
        }
        index += 1;
        let escaped = *bytes.get(index)?;
        match escaped {
            b'\\' => output.push('\\'),
            b'\'' => output.push('\''),
            b'"' => output.push('"'),
            b'n' => output.push('\n'),
            b'r' => output.push('\r'),
            b't' => output.push('\t'),
            _ => return None,
        }
        index += 1;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn download_station(
    connection: &Connection,
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    station_code: &str,
    requested_start: &str,
    requested_end: &str,
    downloads_dir: &Path,
    limiter: &mut RequestRateLimiter,
) -> Result<DownloadedStation> {
    let mut url = format!("{API}documento/download/files");
    url.push_str("?codigoestacao=");
    url.push_str(station_code);
    url.push_str("&tipodocumento=csv&forcenewfiles=N");
    let file_name = format!("ana-{request_id}-{station_code}.zip");
    let path = downloads_dir.join(&file_name);
    let partial_path = downloads_dir.join(format!("{file_name}.part"));
    let manifest_id = db::create_provider_manifest(
        connection,
        request_id,
        PROVIDER,
        ARCHIVE_PRODUCT,
        station_code,
        requested_start,
        requested_end,
        &path.to_string_lossy(),
    )?;
    for attempt_number in 1..=3 {
        limiter.wait();
        let attempt_id = db::begin_attempt(
            connection,
            request_id,
            manifest_id,
            &url,
            attempt_number,
            None,
        )?;
        let authorization = portal.authorization()?;
        let response = match client
            .get(&url)
            .header(
                header::AUTHORIZATION,
                HeaderValue::from_str(&authorization)?,
            )
            .header("HidroWeb-Front", HeaderValue::from_str(&authorization)?)
            .header(header::CONTENT_TYPE, "application/json")
            .send()
        {
            Ok(response) => response,
            Err(_) => {
                db::finish_attempt(connection, attempt_id, None, Some("transport error"), 0)?;
                if attempt_number < 3 {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                let message = "public ANA archive transport error";
                db::update_manifest_failure(connection, manifest_id, message)?;
                bail!(
                    "downloading ANA station {station_code} archive failed: public endpoint transport error"
                );
            }
        };
        let status = response.status();
        if is_transient_status(status) {
            let delay = retry_after(&response)
                .unwrap_or_else(|| Duration::from_secs(attempt_number as u64));
            let message = format!("transient HTTP status {}", status.as_u16());
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            if attempt_number < 3 {
                if delay > MAX_RETRY_AFTER {
                    let message = "public ANA endpoint requested Retry-After longer than five minutes; not retrying";
                    db::update_manifest_failure(connection, manifest_id, message)?;
                    bail!("downloading ANA station {station_code} archive failed: {message}");
                }
                thread::sleep(delay);
                continue;
            }
            db::update_manifest_failure(connection, manifest_id, &message)?;
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        if !status.is_success() {
            let message = format!("HTTP status {}", status.as_u16());
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            db::update_manifest_failure(connection, manifest_id, &message)?;
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        let expected_size = response.content_length();
        if expected_size.is_some_and(|size| size > MAX_DOWNLOAD_BYTES) {
            let message = format!(
                "response exceeds the {}-byte download limit",
                MAX_DOWNLOAD_BYTES
            );
            db::finish_attempt(
                connection,
                attempt_id,
                Some(status.as_u16()),
                Some(&message),
                0,
            )?;
            db::update_manifest_failure(connection, manifest_id, &message)?;
            bail!("downloading ANA station {station_code} archive failed: {message}");
        }
        db::update_manifest_response(
            connection,
            manifest_id,
            None,
            None,
            expected_size,
            "downloading",
        )?;
        let body = match read_bounded_response(response, MAX_DOWNLOAD_BYTES) {
            Ok(body) => body,
            Err(error) => {
                let message =
                    "response exceeded the download limit or ended before its declared length";
                db::finish_attempt(
                    connection,
                    attempt_id,
                    Some(status.as_u16()),
                    Some(message),
                    error.bytes_read,
                )?;
                if attempt_number < 3 && error.retryable() {
                    thread::sleep(Duration::from_secs(attempt_number as u64));
                    continue;
                }
                db::update_manifest_failure(connection, manifest_id, message)?;
                bail!("downloading ANA station {station_code} archive failed: {message}");
            }
        };
        db::finish_attempt(
            connection,
            attempt_id,
            Some(status.as_u16()),
            None,
            body.len() as u64,
        )?;
        let write_result = (|| -> Result<()> {
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial_path)
                .with_context(|| {
                    format!("creating temporary ANA archive {}", partial_path.display())
                })?;
            output.write_all(&body)?;
            output.sync_all()?;
            drop(output);
            fs::rename(&partial_path, &path)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&partial_path);
            db::update_manifest_failure(
                connection,
                manifest_id,
                "could not persist downloaded ANA archive",
            )?;
            return Err(error);
        }
        let sha256 = format!("{:x}", Sha256::digest(&body));
        if let Err(error) =
            db::update_manifest_downloaded(connection, manifest_id, body.len() as u64, &sha256)
        {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        return Ok(DownloadedStation {
            manifest_id,
            path,
            size: body.len() as u64,
        });
    }
    unreachable!("the bounded ANA direct download loop always returns or fails")
}

fn read_bounded_response(
    mut response: Response,
    limit: u64,
) -> std::result::Result<Vec<u8>, BoundedBodyError> {
    let expected_size = response.content_length();
    if expected_size.is_some_and(|size| size > limit) {
        return Err(BoundedBodyError {
            bytes_read: 0,
            message: "response exceeds configured size limit",
        });
    }
    let mut bytes = Vec::with_capacity(expected_size.unwrap_or(0).min(limit) as usize);
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        let read_limit = limit
            .saturating_sub(bytes.len() as u64)
            .saturating_add(1)
            .min(chunk.len() as u64) as usize;
        match response.read(&mut chunk[..read_limit]) {
            Ok(0) => break,
            Ok(size) => {
                if bytes.len() as u64 + size as u64 > limit {
                    return Err(BoundedBodyError {
                        bytes_read: bytes.len() as u64 + size as u64,
                        message: "response exceeds configured size limit",
                    });
                }
                bytes.extend_from_slice(&chunk[..size]);
            }
            Err(_) if expected_size == Some(bytes.len() as u64) => break,
            Err(_) => {
                return Err(BoundedBodyError {
                    bytes_read: bytes.len() as u64,
                    message: "response body read failed",
                });
            }
        }
    }
    if expected_size.is_some_and(|size| size != bytes.len() as u64) {
        return Err(BoundedBodyError {
            bytes_read: bytes.len() as u64,
            message: "response ended before its declared content length",
        });
    }
    Ok(bytes)
}

fn is_transient_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value)
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let time = httpdate::parse_http_date(value).ok()?;
    Some(time.duration_since(SystemTime::now()).unwrap_or_default())
}

#[allow(clippy::too_many_arguments)]
fn parse_archive(
    connection: &mut Connection,
    path: &Path,
    archive_size: u64,
    request_id: &str,
    station_code: &str,
    station_metadata: Option<&Station>,
    start_spec: StartSpec,
    end: NaiveDate,
    variable_filter: Option<&HashSet<String>>,
) -> Result<ParseSummary> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    ensure!(!archive.is_empty(), "ANA archive contains no files");
    ensure!(
        archive.len() <= MAX_ZIP_ENTRIES,
        "ANA archive exceeds the entry-count limit"
    );
    let mut station = station_metadata.cloned().unwrap_or_else(|| Station {
        code: station_code.to_owned(),
        name: None,
        region: None,
        uf: None,
        latitude: None,
        longitude: None,
        elevation_m: None,
        founded_on: None,
    });
    station.code = station_code.to_owned();
    let station_id = db::store_station_for(
        connection,
        PROVIDER,
        STATION_TYPE,
        "hidroweb-conventional-csv",
        &station,
    )?;
    let mut summary = ParseSummary::default();
    summary.counts.fetched_bytes = archive_size;
    let mut state = ParseState {
        connection,
        request_id,
        station_code,
        station_id,
        start_spec,
        end,
        variable_filter,
        summary: &mut summary,
        series: HashMap::new(),
        annual_values: HashMap::new(),
        staged: Vec::new(),
    };
    let mut names = HashSet::new();
    let mut uncompressed_total = 0_u64;
    let mut unparsed_products = Vec::new();
    let mut parsed_products = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        ensure!(
            !name.contains('/')
                && !name.contains('\\')
                && name.starts_with(&format!("{station_code}_"),),
            "ANA archive contains an unexpected entry name"
        );
        ensure!(
            names.insert(name.clone()),
            "ANA archive contains a duplicate entry"
        );
        let product = if name == format!("{station_code}_Chuvas.csv") {
            Some(RAIN_PRODUCT)
        } else if name == format!("{station_code}_Clima.csv") {
            Some(CLIMATE_PRODUCT)
        } else if name == format!("{station_code}_Cotas.csv") {
            Some(STAGE_PRODUCT)
        } else if name == format!("{station_code}_Vazoes.csv") {
            Some(DISCHARGE_PRODUCT)
        } else if name == format!("{station_code}_ResumoDescarga.csv") {
            Some(SUMMARY_PRODUCT)
        } else if name == format!("{station_code}_Sedimentos.csv") {
            Some(SEDIMENT_PRODUCT)
        } else if name == format!("{station_code}_QualAgua.csv") {
            Some(WATER_QUALITY_PRODUCT)
        } else if ["CurvaDescarga.csv", "PerfilTransversal.csv"]
            .iter()
            .any(|suffix| name == format!("{station_code}_{suffix}"))
        {
            unparsed_products.push(name.clone());
            None
        } else {
            bail!("ANA station export contains an unknown source file {name:?}");
        };
        let declared = entry.size();
        ensure!(
            declared <= MAX_CSV_BYTES,
            "ANA CSV exceeds the decompressed-file limit"
        );
        uncompressed_total = uncompressed_total.saturating_add(declared);
        ensure!(
            uncompressed_total <= MAX_ARCHIVE_UNCOMPRESSED_BYTES,
            "ANA archive exceeds the total decompressed-byte limit"
        );
        let content = read_zip_entry(&mut entry, MAX_CSV_BYTES)?;
        ensure!(
            content.len() as u64 == declared,
            "ANA CSV ended before its declared decompressed size"
        );
        if let Some(product) = product {
            parsed_products += 1;
            parse_csv_file(&mut state, &name, product, &content)?;
        }
    }
    ensure!(
        parsed_products > 0,
        "ANA archive contains no supported observation products; known files present: {}",
        unparsed_products.join(", ")
    );
    let invalid_calendar_values = state.summary.invalid_calendar_daily_values.clone();
    for (product, count) in invalid_calendar_values {
        state.summary.warnings.push(format!(
            "ANA station {station_code}: {count} nonempty daily fields in {product} fell outside their calendar month and were omitted because no matching date exists; source status flags were validated but not reinterpreted."
        ));
    }
    db::stage_batch(state.connection, &state.staged)?;
    drop(state);
    if !unparsed_products.is_empty() {
        summary.warnings.push(format!(
            "ANA station {station_code}: source product files were not imported: {}. CurvaDescarga and PerfilTransversal are excluded from observation-series parsing; `--variables all` covers the seven parsed CSV products.",
            unparsed_products.join(", ")
        ));
    }
    if !summary.unverified_measurement_units.is_empty() {
        summary.warnings.push(format!(
            "ANA station {station_code}: QualAgua source measurement fields have no unit verified in the 2012 ANA data dictionary: {}. Values and source statuses were retained with unit_unverified.",
            summary
                .unverified_measurement_units
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (field, count) in &summary.ambiguous_source_cells {
        summary.warnings.push(format!(
            "ANA station {station_code}: {count} {field} source cells have conflicting blank and zero values across duplicate records; the stored observation is NULL and both raw variants are retained in quality flags."
        ));
    }
    Ok(summary)
}

fn validate_variable_filter(filter: &HashSet<String>) -> Result<()> {
    const CLIMATE_PARAMETERS: &[&str] = &[
        "10", "11", "12", "20", "21", "22", "30", "31", "32", "40", "41", "42", "43", "50", "51",
        "52", "60", "61", "62", "70", "71", "80", "90", "91", "92", "100",
    ];
    for code in filter {
        let valid_rain = [
            "daily",
            "monthly_total",
            "monthly_maximum",
            "monthly_rain_days",
            "annual_total_reported",
        ]
        .iter()
        .any(|suffix| (1..=3).any(|method| code == &format!("ana_rain_type{method}_{suffix}")));
        if valid_rain {
            continue;
        }
        if validate_level_or_flow_variable(code) {
            continue;
        }
        if validate_measurement_variable(code) {
            continue;
        }
        let Some(rest) = code.strip_prefix("ana_climate_p") else {
            bail!("unsupported ANA variable code {code:?}");
        };
        let Some((parameter, rest)) = rest.split_once("_h") else {
            bail!("unsupported ANA variable code {code:?}");
        };
        ensure!(
            CLIMATE_PARAMETERS.contains(&parameter),
            "unsupported ANA climate parameter in variable code {code:?}"
        );
        let Some((hour, suffix)) = rest.split_once('_') else {
            bail!("unsupported ANA variable code {code:?}");
        };
        ensure!(
            hour.len() == 4
                && hour.bytes().all(|byte| byte.is_ascii_digit())
                && chrono::NaiveTime::parse_from_str(
                    &format!("{}:{}", &hour[..2], &hour[2..]),
                    "%H:%M"
                )
                .is_ok(),
            "unsupported ANA source hour in variable code {code:?}"
        );
        ensure!(
            matches!(
                suffix,
                "daily"
                    | "monthly_maximum"
                    | "monthly_minimum"
                    | "monthly_mean"
                    | "monthly_total"
                    | "monthly_rain_days"
            ),
            "unsupported ANA climate statistic in variable code {code:?}"
        );
    }
    Ok(())
}

fn validate_measurement_variable(code: &str) -> bool {
    SUMMARY_FIELDS
        .iter()
        .any(|(column, _)| code == format!("ana_resumodescarga_{}", column.to_ascii_lowercase()))
        || SEDIMENT_FIELDS
            .iter()
            .any(|(column, _)| code == format!("ana_sedimentos_{}", column.to_ascii_lowercase()))
        || WATER_QUALITY_FIELDS
            .iter()
            .any(|column| code == format!("ana_qualagua_{}", column.to_ascii_lowercase()))
}

fn validate_level_or_flow_variable(code: &str) -> bool {
    let Some(rest) = code
        .strip_prefix("ana_stage_type")
        .or_else(|| code.strip_prefix("ana_discharge_method"))
    else {
        return false;
    };
    let Some((measurement, rest)) = rest.split_once("_md") else {
        return false;
    };
    if !measurement
        .parse::<u8>()
        .is_ok_and(|value| (1..=5).contains(&value))
    {
        return false;
    }
    let Some((daily_mode, rest)) = rest.split_once("_h") else {
        return false;
    };
    if !matches!(daily_mode, "0" | "1") {
        return false;
    }
    let Some((hour, statistic)) = rest.split_once('_') else {
        return false;
    };
    let valid_hour = hour == "none"
        || (hour.len() == 4
            && hour.bytes().all(|byte| byte.is_ascii_digit())
            && chrono::NaiveTime::parse_from_str(
                &format!("{}:{}", &hour[..2], &hour[2..]),
                "%H:%M",
            )
            .is_ok());
    valid_hour
        && matches!(
            statistic,
            "daily"
                | "monthly_maximum"
                | "monthly_minimum"
                | "monthly_mean"
                | "annual_mean_reported"
        )
}

fn read_zip_entry<R: Read>(entry: &mut zip::read::ZipFile<'_, R>, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut bounded = entry.take(limit + 1);
    bounded.read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "ANA CSV exceeds the decompressed-file limit"
    );
    Ok(bytes)
}

struct SeriesState {
    info: VariableInfo,
    id: i64,
    start: NaiveDate,
}

struct ParseState<'a> {
    connection: &'a mut Connection,
    request_id: &'a str,
    station_code: &'a str,
    station_id: i64,
    start_spec: StartSpec,
    end: NaiveDate,
    variable_filter: Option<&'a HashSet<String>>,
    summary: &'a mut ParseSummary,
    series: HashMap<String, SeriesState>,
    annual_values: HashMap<String, (Option<f64>, String)>,
    staged: Vec<StagedObservation>,
}

#[derive(Clone, Copy)]
enum CsvKind {
    Rain,
    Climate,
    Stage,
    Discharge,
    Summary,
    Sediment,
    WaterQuality,
}

fn parse_csv_file(
    state: &mut ParseState<'_>,
    name: &str,
    product: &str,
    bytes: &[u8],
) -> Result<()> {
    let kind = match product {
        RAIN_PRODUCT => CsvKind::Rain,
        CLIMATE_PRODUCT => CsvKind::Climate,
        STAGE_PRODUCT => CsvKind::Stage,
        DISCHARGE_PRODUCT => CsvKind::Discharge,
        SUMMARY_PRODUCT => CsvKind::Summary,
        SEDIMENT_PRODUCT => CsvKind::Sediment,
        WATER_QUALITY_PRODUCT => CsvKind::WaterQuality,
        _ => bail!("unsupported ANA parser product"),
    };
    let decoded = decode_csv(bytes)?;
    let (header_offset, metadata) = parse_preamble(&decoded, kind)
        .with_context(|| format!("reading ANA CSV preamble in {name}"))?;
    let mut reader = ReaderBuilder::new()
        .delimiter(b';')
        .flexible(true)
        .from_reader(&decoded.as_bytes()[header_offset..]);
    let headers = reader.headers()?.clone();
    let columns = index_headers(&headers)?;
    let known_columns = validate_headers(&columns, kind)?;
    let event_product = matches!(
        kind,
        CsvKind::Summary | CsvKind::Sediment | CsvKind::WaterQuality
    );
    let mut event_rows = Vec::new();
    let mut row_number = 0_u64;
    for record in reader.records() {
        let record = record?;
        if record.iter().all(|value| value.trim().is_empty()) {
            continue;
        }
        row_number += 1;
        ensure!(
            record.len() >= headers.len(),
            "ANA CSV row {row_number} has fewer fields than its header ({} < {})",
            record.len(),
            headers.len()
        );
        ensure!(
            record.len() <= headers.len()
                || record
                    .iter()
                    .skip(headers.len())
                    .all(|value| value.trim().is_empty()),
            "ANA CSV row {row_number} contains unexpected nonempty values beyond the header"
        );
        for (index, header) in headers.iter().enumerate() {
            if !known_columns.contains(header) {
                ensure!(
                    record.get(index).unwrap_or("").trim().is_empty(),
                    "ANA CSV row {row_number} has a nonempty value in unverified source column {header:?}"
                );
            }
        }
        let source_station = field(&record, &columns, "EstacaoCodigo");
        ensure!(
            source_station == state.station_code,
            "ANA CSV station code does not match the requested station"
        );
        if event_product {
            event_rows.push(record);
            state.summary.counts.parsed_rows += 1;
            continue;
        }
        let consistency = field(&record, &columns, "NivelConsistencia").trim();
        let consistency_label = metadata
            .consistency
            .get(consistency)
            .context("ANA row has an unknown or missing consistency code")?
            .clone();
        let raw_date = field(&record, &columns, "Data");
        let month_date = NaiveDate::parse_from_str(raw_date.trim(), "%d/%m/%Y")
            .with_context(|| format!("invalid ANA source date in row {row_number}"))?;
        ensure!(
            month_date.day() == 1,
            "ANA monthly CSV row is not dated on the first day of its month"
        );
        state.summary.counts.parsed_rows += 1;
        match kind {
            CsvKind::Rain => parse_rain_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                &consistency_label,
                raw_date,
                month_date,
                row_number,
            )?,
            CsvKind::Climate => parse_climate_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                &consistency_label,
                raw_date,
                month_date,
                row_number,
            )?,
            CsvKind::Stage => parse_stage_or_discharge_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                &consistency_label,
                raw_date,
                month_date,
                row_number,
                false,
            )?,
            CsvKind::Discharge => parse_stage_or_discharge_row(
                state,
                &record,
                &columns,
                &metadata,
                consistency,
                &consistency_label,
                raw_date,
                month_date,
                row_number,
                true,
            )?,
            CsvKind::Summary | CsvKind::Sediment | CsvKind::WaterQuality => {
                unreachable!("event records are parsed after their source identity is checked")
            }
        }
        if row_number.is_multiple_of(STAGE_BATCH_ROWS as u64) {
            db::stage_batch(state.connection, &state.staged)?;
            state.staged.clear();
        }
    }
    ensure!(row_number > 0, "ANA CSV contains no observation rows");
    if event_product {
        parse_measurement_rows(state, kind, &headers, &columns, &metadata, event_rows)?;
    }
    Ok(())
}

fn parse_measurement_rows(
    state: &mut ParseState<'_>,
    kind: CsvKind,
    headers: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    rows: Vec<StringRecord>,
) -> Result<()> {
    match kind {
        CsvKind::Summary => parse_summary_rows(state, columns, metadata, rows),
        CsvKind::Sediment => parse_sediment_rows(state, headers, columns, metadata, rows),
        CsvKind::WaterQuality => parse_water_quality_rows(state, headers, columns, metadata, rows),
        _ => bail!("ANA event parser received a non-event product"),
    }
}

fn parse_summary_rows(
    state: &mut ParseState<'_>,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    rows: Vec<StringRecord>,
) -> Result<()> {
    let mut seen = HashMap::<String, StringRecord>::new();
    for record in rows {
        let consistency = field(&record, columns, "NivelConsistencia").trim();
        let consistency_label = metadata
            .consistency
            .get(consistency)
            .context("ANA discharge-summary row has an unknown consistency code")?
            .clone();
        let raw_date = field(&record, columns, "Data").trim();
        let (date, observed_at, source_time) =
            parse_event_timestamp(raw_date, field(&record, columns, "Hora"))?;
        let measurement_number = field(&record, columns, "NumMedicao").trim();
        ensure!(
            !measurement_number.is_empty()
                && measurement_number.bytes().all(|byte| byte.is_ascii_digit()),
            "ANA discharge-summary row has a missing or invalid measurement number"
        );
        let source_record_key = format!("measurement={measurement_number}");
        let identity = format!("{consistency}|{observed_at}|{source_record_key}");
        if let Some(previous) = seen.get(&identity) {
            ensure!(
                previous == &record,
                "ANA discharge-summary rows conflict under one source measurement identity"
            );
            continue;
        }
        seen.insert(identity, record.clone());
        let method_code = field(&record, columns, "medidorvazao").trim();
        let method_label = metadata.measurement_methods.get(method_code);
        let dimensions = serde_json::json!({
            "measurement_number": measurement_number,
            "technician": field(&record, columns, "tecnico"),
            "meter_code": method_code,
            "meter_label": method_label,
        });
        for (column, unit) in SUMMARY_FIELDS {
            let info = VariableInfo {
                code: format!("ana_resumodescarga_{}", column.to_ascii_lowercase()),
                unit: (*unit).to_owned(),
                interval: "event".to_owned(),
                statistic: "measurement".to_owned(),
                description: format!("ANA discharge-summary measurement {column}"),
                product: SUMMARY_PRODUCT.to_owned(),
                time_basis: "source_wall_time".to_owned(),
                source_column: (*column).to_owned(),
            };
            emit_value_with_identity(
                state,
                info,
                consistency,
                &consistency_label,
                &observed_at,
                &source_time,
                date,
                date,
                field(&record, columns, column),
                "",
                metadata,
                dimensions.clone(),
                &source_record_key,
                None,
            )?;
        }
    }
    Ok(())
}

struct SedimentRow {
    record: StringRecord,
    ambiguous_temperature: Option<BTreeSet<String>>,
}

fn parse_sediment_rows(
    state: &mut ParseState<'_>,
    headers: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    rows: Vec<StringRecord>,
) -> Result<()> {
    let mut indexes = HashMap::<String, usize>::new();
    let mut coalesced = Vec::<SedimentRow>::new();
    for record in rows {
        let consistency = field(&record, columns, "NivelConsistencia").trim();
        let raw_date = field(&record, columns, "Data").trim();
        let (_, observed_at, _) = parse_event_timestamp(raw_date, field(&record, columns, "Hora"))?;
        let measurement_number = field(&record, columns, "NumMedicao").trim();
        ensure!(
            !measurement_number.is_empty()
                && measurement_number.bytes().all(|byte| byte.is_ascii_digit()),
            "ANA sediment row has a missing or invalid measurement number"
        );
        let source_record_key = format!("measurement={measurement_number};sample={observed_at}");
        let identity = format!("{consistency}|{observed_at}|{source_record_key}");
        if let Some(index) = indexes.get(&identity).copied() {
            let previous = &mut coalesced[index];
            for (field_index, column) in headers.iter().enumerate() {
                let before = previous.record.get(field_index).unwrap_or("");
                let after = record.get(field_index).unwrap_or("");
                if before == after {
                    continue;
                }
                ensure!(
                    column == "TemperaturaDaAgua" && is_blank_zero_pair(before, after),
                    "ANA sediment rows conflict under one source measurement identity in column {column:?}"
                );
                let variants = previous
                    .ambiguous_temperature
                    .get_or_insert_with(BTreeSet::new);
                variants.insert(before.to_owned());
                variants.insert(after.to_owned());
            }
        } else {
            indexes.insert(identity, coalesced.len());
            coalesced.push(SedimentRow {
                record,
                ambiguous_temperature: None,
            });
        }
    }

    for row in coalesced {
        let SedimentRow {
            record,
            ambiguous_temperature,
        } = row;
        let consistency = field(&record, columns, "NivelConsistencia").trim();
        let consistency_label = metadata
            .consistency
            .get(consistency)
            .context("ANA sediment row has an unknown consistency code")?
            .clone();
        let raw_date = field(&record, columns, "Data").trim();
        let (sample_date, sample_observed_at, sample_source_time) =
            parse_event_timestamp(raw_date, field(&record, columns, "Hora"))?;
        let (discharge_date, discharge_observed_at, discharge_source_time) = parse_event_timestamp(
            field(&record, columns, "DataLiq"),
            field(&record, columns, "HoraLiq"),
        )?;
        let measurement_number = field(&record, columns, "NumMedicao").trim();
        let source_record_key =
            format!("measurement={measurement_number};sample={sample_observed_at}");
        let dimensions = serde_json::json!({
            "measurement_number": measurement_number,
            "sediment_sample_observed_at": sample_observed_at,
            "corresponding_discharge_date": field(&record, columns, "DataLiq"),
            "corresponding_discharge_time": field(&record, columns, "HoraLiq"),
            "corresponding_discharge_observed_at": discharge_observed_at,
            "corresponding_discharge_measurement_number": field(&record, columns, "NumMedicaoLiq"),
            "observations": field(&record, columns, "Observacoes"),
        });
        for (column, unit) in SEDIMENT_FIELDS {
            let mut raw_value = field(&record, columns, column);
            let linked_discharge = matches!(
                *column,
                "Cota" | "Vazao" | "AreaMolhada" | "Largura" | "VelMedia"
            );
            let (date, observed_at, source_time) = if linked_discharge {
                (
                    discharge_date,
                    &discharge_observed_at,
                    &discharge_source_time,
                )
            } else {
                (sample_date, &sample_observed_at, &sample_source_time)
            };
            let mut cell_dimensions = dimensions.clone();
            cell_dimensions["measurement_time_context"] =
                serde_json::Value::String(if linked_discharge {
                    "corresponding_liquid_discharge".to_owned()
                } else {
                    "sediment_sample".to_owned()
                });
            if *column == "TemperaturaDaAgua"
                && let Some(variants) = &ambiguous_temperature
            {
                raw_value = "";
                state.summary.counts.rejected += 1;
                *state
                    .summary
                    .ambiguous_source_cells
                    .entry("Sedimentos.TemperaturaDaAgua".to_owned())
                    .or_default() += 1;
                cell_dimensions["source_value_variants"] = serde_json::json!(variants);
                cell_dimensions["source_cell_ambiguous"] = serde_json::Value::Bool(true);
            }
            let info = VariableInfo {
                code: format!("ana_sedimentos_{}", column.to_ascii_lowercase()),
                unit: (*unit).to_owned(),
                interval: "event".to_owned(),
                statistic: "measurement".to_owned(),
                description: format!("ANA suspended-sediment measurement {column}"),
                product: SEDIMENT_PRODUCT.to_owned(),
                time_basis: "source_wall_time".to_owned(),
                source_column: (*column).to_owned(),
            };
            emit_value_with_identity(
                state,
                info,
                consistency,
                &consistency_label,
                observed_at,
                source_time,
                date,
                date,
                raw_value,
                "",
                metadata,
                cell_dimensions,
                &source_record_key,
                None,
            )?;
        }
    }
    Ok(())
}

fn is_blank_zero_pair(left: &str, right: &str) -> bool {
    let is_blank = |value: &str| value.trim().is_empty();
    let is_zero = |value: &str| parse_value(value).ok().flatten() == Some(0.0);
    (is_blank(left) && is_zero(right)) || (is_zero(left) && is_blank(right))
}

struct WaterQualityRow {
    record: StringRecord,
    statuses: Vec<BTreeSet<String>>,
    rain_conditions: BTreeSet<String>,
}

fn parse_water_quality_rows(
    state: &mut ParseState<'_>,
    headers: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    rows: Vec<StringRecord>,
) -> Result<()> {
    let status_column = "QualAguaStatus do 1 ao 147";
    let status_index = *columns
        .get(status_column)
        .context("ANA QualAgua CSV is missing the verified status vector")?;
    ensure!(
        status_index == headers.len() - 1
            && headers
                .iter()
                .skip(9)
                .take(WATER_QUALITY_FIELDS.len())
                .eq(WATER_QUALITY_FIELDS.iter().copied()),
        "ANA QualAgua measurement fields do not match the verified source status-vector order"
    );
    let mut indexes = HashMap::<String, usize>::new();
    let mut coalesced = Vec::<WaterQualityRow>::new();
    for record in rows {
        let consistency = field(&record, columns, "NivelConsistencia").trim();
        let raw_date = field(&record, columns, "Data").trim();
        let (_, observed_at, _) = parse_event_timestamp(raw_date, field(&record, columns, "Hora"))?;
        let source_record_key = water_quality_record_key(&record, columns)?;
        let identity = format!("{consistency}|{observed_at}|{source_record_key}");
        let statuses =
            parse_quality_status_vector(record.get(status_index).unwrap_or(""), metadata)?;
        let rain = field(&record, columns, "Choveu").trim().to_owned();
        ensure!(
            metadata.rain_during_sampling.contains_key(&rain),
            "ANA QualAgua row has an unknown or missing rain-condition code"
        );
        if let Some(index) = indexes.get(&identity).copied() {
            let previous = &mut coalesced[index];
            for column in WATER_QUALITY_FIELDS {
                ensure!(
                    field(&previous.record, columns, column) == field(&record, columns, column),
                    "ANA QualAgua rows conflict in a measurement value under one sample identity"
                );
            }
            previous.rain_conditions.insert(rain);
            for (previous, current) in previous.statuses.iter_mut().zip(statuses) {
                previous.extend(current);
            }
        } else {
            indexes.insert(identity, coalesced.len());
            coalesced.push(WaterQualityRow {
                record,
                statuses,
                rain_conditions: BTreeSet::from([rain]),
            });
        }
    }

    for row in coalesced {
        let record = row.record;
        let consistency = field(&record, columns, "NivelConsistencia").trim();
        let consistency_label = metadata
            .consistency
            .get(consistency)
            .context("ANA QualAgua row has an unknown consistency code")?
            .clone();
        let raw_date = field(&record, columns, "Data").trim();
        let (date, observed_at, source_time) =
            parse_event_timestamp(raw_date, field(&record, columns, "Hora"))?;
        let source_record_key = water_quality_record_key(&record, columns)?;
        let measurement_number = field(&record, columns, "NumMedicao").trim();
        let horizontal_code = field(&record, columns, "PosHorizColeta").trim();
        let vertical_code = field(&record, columns, "PosVertColeta").trim();
        let horizontal_label = validate_source_dimension(
            horizontal_code,
            &metadata.horizontal_positions,
            "horizontal collection position",
        )?;
        let vertical_label = validate_source_dimension(
            vertical_code,
            &metadata.vertical_positions,
            "vertical collection position",
        )?;
        let rain_labels = row
            .rain_conditions
            .iter()
            .map(|code| metadata.rain_during_sampling.get(code).cloned())
            .collect::<Vec<_>>();
        let dimensions = serde_json::json!({
            "measurement_number": measurement_number,
            "horizontal_collection_position_code": horizontal_code,
            "horizontal_collection_position_label": horizontal_label,
            "vertical_collection_position_code": vertical_code,
            "vertical_collection_position_label": vertical_label,
            "source_depth": field(&record, columns, "Profundidade"),
            "rain_during_sampling_codes": row.rain_conditions,
            "rain_during_sampling_labels": rain_labels,
        });
        for (index, column) in WATER_QUALITY_FIELDS.iter().enumerate() {
            let unit = water_quality_unit(column);
            if unit == "unit_unverified" {
                state
                    .summary
                    .unverified_measurement_units
                    .insert((*column).to_owned());
            }
            let info = VariableInfo {
                code: format!("ana_qualagua_{}", column.to_ascii_lowercase()),
                unit: unit.to_owned(),
                interval: "event".to_owned(),
                statistic: "sample_measurement".to_owned(),
                description: format!("ANA water-quality measurement {column}"),
                product: WATER_QUALITY_PRODUCT.to_owned(),
                time_basis: "source_wall_time".to_owned(),
                source_column: (*column).to_owned(),
            };
            let statuses = row.statuses[index].iter().cloned().collect::<Vec<_>>();
            emit_value_with_identity(
                state,
                info,
                consistency,
                &consistency_label,
                &observed_at,
                &source_time,
                date,
                date,
                field(&record, columns, column),
                statuses.first().map_or("", String::as_str),
                metadata,
                dimensions.clone(),
                &source_record_key,
                Some(&statuses),
            )?;
        }
    }
    Ok(())
}

fn water_quality_record_key(
    record: &StringRecord,
    columns: &HashMap<String, usize>,
) -> Result<String> {
    let raw_depth = field(record, columns, "Profundidade").trim();
    let canonical_depth = match parse_value(raw_depth).context("invalid ANA QualAgua depth")? {
        Some(0.0) => "0".to_owned(),
        Some(value) => value.to_string(),
        None => String::new(),
    };
    Ok(serde_json::json!({
        "measurement_number": field(record, columns, "NumMedicao").trim(),
        "horizontal_collection_position": field(record, columns, "PosHorizColeta").trim(),
        "vertical_collection_position": field(record, columns, "PosVertColeta").trim(),
        "depth": canonical_depth,
    })
    .to_string())
}

fn parse_quality_status_vector(
    raw: &str,
    metadata: &SourceMetadata,
) -> Result<Vec<BTreeSet<String>>> {
    let normalized = raw.trim().strip_prefix('\'').unwrap_or(raw.trim());
    let statuses = normalized.split(';').map(str::trim).collect::<Vec<_>>();
    ensure!(
        statuses.len() == WATER_QUALITY_FIELDS.len(),
        "ANA QualAgua status vector length does not match its 147 measurement columns"
    );
    statuses
        .into_iter()
        .map(|status| {
            validate_status(status, metadata)?;
            Ok(BTreeSet::from([status.to_owned()]))
        })
        .collect()
}

fn validate_source_dimension<'a>(
    code: &'a str,
    dictionary: &'a HashMap<String, String>,
    description: &str,
) -> Result<Option<&'a String>> {
    if code.is_empty() {
        return Ok(None);
    }
    dictionary
        .get(code)
        .map(Some)
        .with_context(|| format!("ANA QualAgua row has an unknown {description} code"))
}

fn parse_event_timestamp(raw_date: &str, raw_hour: &str) -> Result<(NaiveDate, String, String)> {
    let date = NaiveDate::parse_from_str(raw_date.trim(), "%d/%m/%Y")
        .context("invalid ANA event measurement date")?;
    let raw_hour = raw_hour.trim();
    let hour = raw_hour.strip_prefix("01/01/1900 ").unwrap_or(raw_hour);
    let time = chrono::NaiveTime::parse_from_str(hour, "%H:%M")
        .context("ANA event time must be HH:MM or the source dummy date 01/01/1900 HH:MM")?;
    ensure!(
        time.format("%H:%M").to_string() == hour,
        "ANA event time must use the verified HH:MM format"
    );
    let hour_text = time.format("%H:%M").to_string();
    let observed_at = format!("{}T{hour_text}", date.format("%Y-%m-%d"));
    let source_time = format!("{raw_date}; {}", raw_hour.trim());
    Ok((date, observed_at, source_time))
}

fn water_quality_unit(column: &str) -> &'static str {
    match column {
        "TempAr" | "TempAmostra" => "°C",
        "pH" | "Acidez" | "Transparencia" | "IQA" => "no_unit",
        "Cor" => "mg Pt/Co",
        "Turbidez" => "FTU",
        "CondutividadeEletrica" => "uS/cm at 20°C",
        "DurezaTotal" => "mg/L as CaCO3",
        "DQO" | "DBO" | "OD" | "OxigenioMeioAcido" => "mg/L as O2",
        "SolDissolvidosFixos" => "mg/L at 180°C",
        "Cloretos" => "mg/L as Cl",
        "Sulfatos" => "mg/L as SO4",
        "Sulfetos" => "mg/L as S",
        "Fluoretos" => "mg/L as F",
        "FosfatoTotal" => "mg/L as P",
        "Cianetos" => "mg/L as CN",
        "NitrogenioTotal"
        | "AmoniaNaoIonizavel"
        | "NitrogenioAmoniacal"
        | "Nitratos"
        | "Nitritos"
        | "Amoniaco"
        | "NitrogenioTotalKJELDAHL" => "mg/L as N",
        "Aluminio" => "mg/L as Al",
        "Arsenio" => "mg/L as As",
        "Cadmio" => "mg/L as Cd",
        "Chumbo" => "mg/L as Pb",
        "Cobre" => "mg/L as Cu",
        "CromoTrivalente" | "CromoHexavalente" | "CromoTotal" => "mg/L as Cr",
        "FerroTotal" => "mg/L as Fe",
        "Manganes" => "mg/L as Mn",
        "Mercurio" => "mg/L as Hg",
        "Niquel" => "mg/L as Ni",
        "Zinco" => "mg/L as Zn",
        "IndiceFenois" => "mg/L as C6H5OH",
        "ColiformesTotais" | "ColiformesFecais" | "Salmonelas" | "Colifagos" => "NMP/100 mL",
        "CloroResidual" => "mg/L as Cl",
        "Bario" => "mg/L as Ba",
        "Berilio" => "mg/L as Be",
        "Boro" => "mg/L as B",
        "Cobalto" => "mg/L as Co",
        "Estanho" => "mg/L as Sn",
        "Litio" => "mg/L as Li",
        "Prata" => "mg/L as Ag",
        "Selenio" => "mg/L as Se",
        "UranioTotal" => "mg/L as U",
        "Vanadio" => "mg/L as V",
        "EstreptococosFecais" => "NMP/100 mL",
        "BacteriasHeterotroficas" | "Fungos" | "ContagemBacteriasPlaca" => "UFC/mL",
        "Protozoarios" | "ZooplanctonTotal" => "number of organisms/mL",
        "Algas" => "number of UPA/mL",
        "Clorofila" => "mg/L as pheophytin",
        "CarbonoOrganicoTotal" => "mg/L as C",
        "OrtofosfatoTotal" => "mg/L as PO4",
        "SodioTotal" => "mg/L as Na",
        "MagnesioTotal" => "mg/L as Mg",
        "SilicaDissolvida" => "mg/L as SiO2",
        "PotassioTotal" => "mg/L as K",
        "CalcioTotal" => "mg/L as Ca",
        "DescargaLiquida" => "m3/s",
        "FosforoTotal" => "mg/L as P",
        "BismutoTotal" => "mg/L as Bi",
        "FitoplanctonTotal" | "EnteroBacteriasPatogenicas" => "number of organisms/mL",
        "Dureza"
        | "SolTotais"
        | "SolFixos"
        | "SolVolateis"
        | "SolSuspensaoTotais"
        | "SolSuspensaoFixos"
        | "SolSuspensaoVolateis"
        | "SolDissolvidosTotais"
        | "SolDissolvidosVolateis"
        | "SolSedimentaveis"
        | "AlcalinidadeCO3"
        | "AlcalinidadeHCO3"
        | "AlcalinidadeOH"
        | "CompostosOrganoclorados"
        | "CompostosOrganofosforados"
        | "Benzeno"
        | "BenzoAPireno"
        | "n11Dicloroeteno"
        | "n12Dicloroetano"
        | "Pentaclorofenol"
        | "Tetracloroeteno"
        | "Tricloroeteno"
        | "TetracloretoCarbono"
        | "n246Triclorofenol"
        | "Aldrin"
        | "Clordano"
        | "DDT"
        | "Dieldrin"
        | "Endrin"
        | "Endossulfan"
        | "EpoxidoHeptacloro"
        | "Heptacloro"
        | "Lindano"
        | "Metoxicloro"
        | "DodecacloroNonacloro"
        | "BifenilasPolicloradas"
        | "Toxafeno"
        | "Demeton"
        | "Gution"
        | "Malation"
        | "Paration"
        | "Carbaril"
        | "Acido24Diclorofenoxiacetico"
        | "n245TP"
        | "n245T"
        | "BHC"
        | "Ethion"
        | "DySystonDisulfton"
        | "Phosdrin"
        | "DDEPP"
        | "AzinfosEtil"
        | "Diazinon"
        | "OleosGraxas"
        | "Hidrocarbonetos"
        | "MetilParation"
        | "NitrogenioOrganico"
        | "NitrogenioAlbuminoide" => "mg/L",
        "Detergentes" => "mg/L as LAS",
        "AlcalinidadeTotal" => "mg/L as CaCO3",
        _ => "unit_unverified",
    }
}

fn decode_csv(bytes: &[u8]) -> Result<String> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_owned());
    }
    let (text, _, _) = WINDOWS_1252.decode(bytes);
    Ok(text.into_owned())
}

fn parse_preamble(text: &str, kind: CsvKind) -> Result<(usize, SourceMetadata)> {
    let mut offset = 0;
    let mut header_offset = None;
    let mut consistency = HashMap::new();
    let mut measurement_types = HashMap::new();
    let mut stage_measurement_types = HashMap::new();
    let mut discharge_methods = HashMap::new();
    let mut daily_modes = HashMap::new();
    let mut statuses = HashMap::new();
    let mut climate_parameters = HashMap::new();
    let mut measurement_methods = HashMap::new();
    let mut horizontal_positions = HashMap::new();
    let mut vertical_positions = HashMap::new();
    let mut rain_during_sampling = HashMap::new();
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']).trim();
        if line.starts_with("EstacaoCodigo;NivelConsistencia;Data;") {
            header_offset = Some(offset);
            break;
        }
        if let Some((label, value)) = line.split_once(':') {
            match label.trim() {
                "NivelConsistencia" => consistency = parse_code_dictionary(value),
                "TipoMedicaoChuvas" => measurement_types = parse_code_dictionary(value),
                "TipoMedicaoCotas" => stage_measurement_types = parse_code_dictionary(value),
                "MetodoObtencaoVazoes" => discharge_methods = parse_code_dictionary(value),
                "MedidorVazao" => measurement_methods = parse_code_dictionary(value),
                "PosHorizColeta" => horizontal_positions = parse_code_dictionary(value),
                "PosVertColeta" => vertical_positions = parse_code_dictionary(value),
                "Choveu" => rain_during_sampling = parse_code_dictionary(value),
                "MediaDiaria" => {
                    daily_modes.insert("0".to_owned(), "instantaneous".to_owned());
                    daily_modes.insert("1".to_owned(), "daily_mean".to_owned());
                }
                "Status" => statuses = parse_code_dictionary(value),
                _ => {}
            }
        } else if let Some((code, description)) = line.split_once(" - ")
            && let Ok(code) = code.trim().parse::<u16>()
            && matches!(kind, CsvKind::Climate)
        {
            let (description, unit) = if let Some(start) = description.rfind('(') {
                if description.ends_with(')') {
                    (
                        description[..start].trim().to_owned(),
                        description[start + 1..description.len() - 1]
                            .trim()
                            .to_owned(),
                    )
                } else {
                    (description.trim().to_owned(), "unlabeled".to_owned())
                }
            } else {
                (description.trim().to_owned(), "unlabeled".to_owned())
            };
            climate_parameters.insert(
                code.to_string(),
                ClimateParameter {
                    description,
                    unit: if unit.is_empty() {
                        "unlabeled".to_owned()
                    } else {
                        unit
                    },
                },
            );
        } else if matches!(kind, CsvKind::Summary)
            && line
                .split_once('=')
                .is_some_and(|(code, _)| code.trim().bytes().all(|byte| byte.is_ascii_digit()))
        {
            measurement_methods.extend(parse_code_dictionary(line));
        }
        offset += raw_line.len();
    }
    let header_offset = header_offset.context("ANA CSV header was not found after its preamble")?;
    ensure!(
        consistency.contains_key("1") && consistency.contains_key("2"),
        "ANA CSV does not describe its source consistency levels"
    );
    if matches!(
        kind,
        CsvKind::Rain
            | CsvKind::Climate
            | CsvKind::Stage
            | CsvKind::Discharge
            | CsvKind::WaterQuality
    ) {
        ensure!(
            !statuses.is_empty(),
            "ANA CSV does not describe its status codes"
        );
    }
    match kind {
        CsvKind::Rain => ensure!(
            measurement_types.contains_key("1")
                && measurement_types.contains_key("2")
                && measurement_types.contains_key("3"),
            "ANA rainfall CSV does not describe its measurement types"
        ),
        CsvKind::Climate => ensure!(
            !climate_parameters.is_empty(),
            "ANA climate CSV does not describe its parameters"
        ),
        CsvKind::Stage => {
            ensure!(
                !stage_measurement_types.is_empty(),
                "ANA stage CSV does not describe its measurement types"
            );
            ensure!(
                !daily_modes.is_empty(),
                "ANA stage CSV does not describe MediaDiaria"
            );
        }
        CsvKind::Discharge => {
            ensure!(
                !discharge_methods.is_empty(),
                "ANA discharge CSV does not describe its methods"
            );
            ensure!(
                !daily_modes.is_empty(),
                "ANA discharge CSV does not describe MediaDiaria"
            );
        }
        CsvKind::Summary => ensure!(
            !measurement_methods.is_empty(),
            "ANA discharge-summary CSV does not describe its measurement methods"
        ),
        CsvKind::Sediment => {}
        CsvKind::WaterQuality => {
            ensure!(
                !horizontal_positions.is_empty(),
                "ANA quality CSV does not describe its horizontal collection positions"
            );
            ensure!(
                !vertical_positions.is_empty(),
                "ANA quality CSV does not describe its vertical collection positions"
            );
            ensure!(
                !rain_during_sampling.is_empty(),
                "ANA quality CSV does not describe its rain-condition codes"
            );
        }
    }
    Ok((
        header_offset,
        SourceMetadata {
            consistency,
            measurement_types,
            stage_measurement_types,
            discharge_methods,
            daily_modes,
            statuses,
            climate_parameters,
            measurement_methods,
            horizontal_positions,
            vertical_positions,
            rain_during_sampling,
        },
    ))
}

fn parse_code_dictionary(value: &str) -> HashMap<String, String> {
    value
        .split([',', ';'])
        .filter_map(|item| {
            let (code, label) = item.split_once('=')?;
            Some((code.trim().to_owned(), label.trim().to_owned()))
        })
        .collect()
}

fn index_headers(headers: &StringRecord) -> Result<HashMap<String, usize>> {
    let mut columns = HashMap::new();
    for (index, header) in headers.iter().enumerate() {
        ensure!(
            !header.trim().is_empty(),
            "ANA CSV header has an unnamed column"
        );
        ensure!(
            columns.insert(header.to_owned(), index).is_none(),
            "ANA CSV contains a duplicate column name"
        );
    }
    Ok(columns)
}

fn validate_headers(columns: &HashMap<String, usize>, kind: CsvKind) -> Result<HashSet<String>> {
    let mut required = ["EstacaoCodigo", "NivelConsistencia", "Data"]
        .into_iter()
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    match kind {
        CsvKind::Rain => required.extend(
            [
                "TipoMedicaoChuvas",
                "Maxima",
                "Total",
                "DiaMaxima",
                "NumDiasDeChuva",
                "MaximaStatus",
                "TotalStatus",
                "NumDiasDeChuvaStatus",
                "TotalAnual",
                "TotalAnualStatus",
            ]
            .into_iter()
            .map(str::to_owned),
        ),
        CsvKind::Climate => required.extend(
            [
                "Hora",
                "ParametroClima",
                "Maxima",
                "Minima",
                "Media",
                "Total",
                "DiaMaxima",
                "DiaMinima",
                "NumDiasDeChuva",
                "MaximaStatus",
                "MinimaStatus",
                "MediaStatus",
                "TotalStatus",
                "NumDiasDeChuvaStatus",
            ]
            .into_iter()
            .map(str::to_owned),
        ),
        CsvKind::Stage | CsvKind::Discharge => {
            required.extend(
                [
                    "MediaDiaria",
                    "Maxima",
                    "Minima",
                    "Media",
                    "DiaMaxima",
                    "DiaMinima",
                    "MaximaStatus",
                    "MinimaStatus",
                    "MediaStatus",
                    "MediaAnual",
                    "MediaAnualStatus",
                ]
                .into_iter()
                .map(str::to_owned),
            );
            required.insert(if matches!(kind, CsvKind::Stage) {
                "TipoMedicaoCotas".to_owned()
            } else {
                "MetodoObtencaoVazoes".to_owned()
            });
            ensure!(
                columns.contains_key("Hora") || columns.contains_key("hora"),
                "ANA level or flow CSV is missing verified source hour column 'Hora' or 'hora'"
            );
        }
        CsvKind::Summary => {
            required.extend(
                ["Hora", "NumMedicao", "tecnico", "medidorvazao"]
                    .into_iter()
                    .map(str::to_owned),
            );
            required.extend(
                SUMMARY_FIELDS
                    .iter()
                    .map(|(column, _)| (*column).to_owned()),
            );
        }
        CsvKind::Sediment => {
            required.extend(
                [
                    "Hora",
                    "NumMedicao",
                    "DataLiq",
                    "HoraLiq",
                    "NumMedicaoLiq",
                    "Observacoes",
                ]
                .into_iter()
                .map(str::to_owned),
            );
            required.extend(
                SEDIMENT_FIELDS
                    .iter()
                    .map(|(column, _)| (*column).to_owned()),
            );
        }
        CsvKind::WaterQuality => {
            required.extend(
                [
                    "Hora",
                    "NumMedicao",
                    "PosHorizColeta",
                    "PosVertColeta",
                    "Choveu",
                    "Profundidade",
                    "QualAguaStatus do 1 ao 147",
                ]
                .into_iter()
                .map(str::to_owned),
            );
            required.extend(
                WATER_QUALITY_FIELDS
                    .iter()
                    .map(|column| (*column).to_owned()),
            );
            ensure!(
                columns.len() == 157,
                "ANA QualAgua CSV has an unexpected column count; its measurement and status mapping must be verified before import"
            );
        }
    }
    match kind {
        CsvKind::Rain | CsvKind::Stage | CsvKind::Discharge => {
            let prefix = match kind {
                CsvKind::Rain => "Chuva",
                CsvKind::Stage => "Cota",
                CsvKind::Discharge => "Vazao",
                _ => unreachable!(),
            };
            for day in 1..=31 {
                required.insert(format!("{prefix}{day:02}"));
                required.insert(format!("{prefix}{day:02}Status"));
            }
        }
        CsvKind::Climate => {
            for day in 1..=31 {
                required.insert(format!("Clima{day:02}"));
                required.insert(format!("Clima{day:02}Status"));
            }
        }
        CsvKind::Summary | CsvKind::Sediment | CsvKind::WaterQuality => {}
    }
    for name in &required {
        ensure!(
            columns.contains_key(name),
            "ANA CSV is missing verified source column {name:?}"
        );
    }
    let mut known = required;
    if columns.contains_key("Hora") {
        known.insert("Hora".to_owned());
    }
    if columns.contains_key("hora") {
        known.insert("hora".to_owned());
    }
    Ok(known)
}

fn field<'a>(record: &'a StringRecord, columns: &HashMap<String, usize>, name: &str) -> &'a str {
    columns
        .get(name)
        .and_then(|index| record.get(*index))
        .unwrap_or("")
}

fn field_any<'a>(
    record: &'a StringRecord,
    columns: &HashMap<String, usize>,
    names: &[&str],
) -> &'a str {
    names
        .iter()
        .find_map(|name| columns.get(*name).and_then(|index| record.get(*index)))
        .unwrap_or("")
}

#[allow(clippy::too_many_arguments)]
fn parse_rain_row(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    _row_number: u64,
) -> Result<()> {
    let measurement_type = field(record, columns, "TipoMedicaoChuvas").trim();
    let measurement_label = metadata
        .measurement_types
        .get(measurement_type)
        .context("ANA rainfall row has an unknown or missing measurement type")?
        .clone();
    let month_end = month_end(month_date)?;
    let daily_code = format!("ana_rain_type{measurement_type}_daily");
    let daily_description = format!("Daily rainfall ({measurement_label})");
    let time_basis = "date_only";
    for day in 1..=31 {
        let value_column = format!("Chuva{day:02}");
        let status_column = format!("Chuva{day:02}Status");
        let raw_value = field(record, columns, &value_column);
        let raw_status = field(record, columns, &status_column);
        let date = match month_date.with_day(day) {
            Some(date) => date,
            None => {
                omit_invalid_calendar_day(state, RAIN_PRODUCT, raw_value, raw_status, metadata)?;
                continue;
            }
        };
        let info = VariableInfo {
            code: daily_code.clone(),
            unit: "mm".to_owned(),
            interval: "day".to_owned(),
            statistic: "daily_total".to_owned(),
            description: daily_description.clone(),
            product: RAIN_PRODUCT.to_owned(),
            time_basis: time_basis.to_owned(),
            source_column: "ChuvaNN (calendar day)".to_owned(),
        };
        emit_value(
            state,
            info,
            consistency,
            consistency_label,
            &date.format("%Y-%m-%d").to_string(),
            &format!("{raw_date}; day {day:02}"),
            date,
            date,
            raw_value,
            raw_status,
            metadata,
            serde_json::json!({"measurement_type_code": measurement_type, "measurement_type": measurement_label}),
        )?;
    }
    emit_rain_monthly(
        state,
        record,
        columns,
        metadata,
        consistency,
        consistency_label,
        raw_date,
        month_date,
        month_end,
        measurement_type,
        &measurement_label,
        "Total",
        "TotalStatus",
        "total",
        "Monthly rainfall total",
        "mm",
        None,
    )?;
    emit_rain_monthly(
        state,
        record,
        columns,
        metadata,
        consistency,
        consistency_label,
        raw_date,
        month_date,
        month_end,
        measurement_type,
        &measurement_label,
        "Maxima",
        "MaximaStatus",
        "maximum",
        "Monthly maximum daily rainfall",
        "mm",
        Some(field(record, columns, "DiaMaxima")),
    )?;
    emit_rain_monthly(
        state,
        record,
        columns,
        metadata,
        consistency,
        consistency_label,
        raw_date,
        month_date,
        month_end,
        measurement_type,
        &measurement_label,
        "NumDiasDeChuva",
        "NumDiasDeChuvaStatus",
        "rain_days",
        "Monthly number of rainy days",
        "days",
        None,
    )?;
    emit_rain_annual_total(
        state,
        record,
        columns,
        metadata,
        consistency,
        consistency_label,
        raw_date,
        month_date,
        month_end,
        measurement_type,
        &measurement_label,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_rain_annual_total(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    month_end: NaiveDate,
    measurement_type: &str,
    measurement_label: &str,
) -> Result<()> {
    let info = VariableInfo {
        code: format!("ana_rain_type{measurement_type}_annual_total_reported"),
        unit: "mm".to_owned(),
        interval: "month".to_owned(),
        statistic: "annual_total_reported".to_owned(),
        description: format!(
            "Annual rainfall total reported for a source month ({measurement_label})"
        ),
        product: RAIN_PRODUCT.to_owned(),
        time_basis: "date_only".to_owned(),
        source_column: "TotalAnual".to_owned(),
    };
    emit_value(
        state,
        info,
        consistency,
        consistency_label,
        &month_date.format("%Y-%m-%d").to_string(),
        &format!(
            "{raw_date}; annual total reported for {}",
            month_date.year()
        ),
        month_date,
        month_end,
        field(record, columns, "TotalAnual"),
        field(record, columns, "TotalAnualStatus"),
        metadata,
        serde_json::json!({
            "measurement_type_code": measurement_type,
            "measurement_type": measurement_label,
            "aggregation_year": month_date.year(),
            "source_reporting_month": month_date.format("%Y-%m").to_string(),
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_rain_monthly(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    month_end: NaiveDate,
    measurement_type: &str,
    measurement_label: &str,
    value_column: &str,
    status_column: &str,
    suffix: &str,
    description: &str,
    unit: &str,
    day_of_maximum: Option<&str>,
) -> Result<()> {
    let info = VariableInfo {
        code: format!("ana_rain_type{measurement_type}_monthly_{suffix}"),
        unit: unit.to_owned(),
        interval: "month".to_owned(),
        statistic: suffix.to_owned(),
        description: format!("{description} ({measurement_label})"),
        product: RAIN_PRODUCT.to_owned(),
        time_basis: "date_only".to_owned(),
        source_column: value_column.to_owned(),
    };
    let mut dimensions = serde_json::json!({"measurement_type_code": measurement_type, "measurement_type": measurement_label});
    if let Some(day) = day_of_maximum {
        dimensions["day_of_maximum"] = serde_json::Value::String(day.trim().to_owned());
    }
    emit_value(
        state,
        info,
        consistency,
        consistency_label,
        &month_date.format("%Y-%m-%d").to_string(),
        raw_date,
        month_date,
        month_end,
        field(record, columns, value_column),
        field(record, columns, status_column),
        metadata,
        dimensions,
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_climate_row(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    row_number: u64,
) -> Result<()> {
    let parameter_code = field(record, columns, "ParametroClima").trim();
    let parameter = metadata
        .climate_parameters
        .get(parameter_code)
        .context("ANA climate row has an unknown or missing parameter code")?
        .clone();
    let raw_hour = field(record, columns, "Hora").trim();
    let hour = chrono::NaiveTime::parse_from_str(raw_hour, "%H:%M")
        .with_context(|| format!("invalid ANA source hour in row {row_number}"))?;
    let hour_text = hour.format("%H:%M").to_string();
    let hour_code = hour.format("%H%M").to_string();
    let month_end = month_end(month_date)?;
    let daily_code = format!("ana_climate_p{parameter_code}_h{hour_code}_daily");
    let daily_description = format!("{} at {hour_text}, daily reading", parameter.description);
    for day in 1..=31 {
        let value_column = format!("Clima{day:02}");
        let status_column = format!("Clima{day:02}Status");
        let raw_value = field(record, columns, &value_column);
        let raw_status = field(record, columns, &status_column);
        let date = match month_date.with_day(day) {
            Some(date) => date,
            None => {
                omit_invalid_calendar_day(state, CLIMATE_PRODUCT, raw_value, raw_status, metadata)?;
                continue;
            }
        };
        let info = VariableInfo {
            code: daily_code.clone(),
            unit: parameter.unit.clone(),
            interval: "day".to_owned(),
            statistic: "reading".to_owned(),
            description: daily_description.clone(),
            product: CLIMATE_PRODUCT.to_owned(),
            time_basis: "source_wall_time".to_owned(),
            source_column: "ClimaNN (calendar day)".to_owned(),
        };
        emit_value(
            state,
            info,
            consistency,
            consistency_label,
            &format!("{}T{hour_text}", date.format("%Y-%m-%d")),
            &format!("{raw_date} {raw_hour}; day {day:02}"),
            date,
            date,
            raw_value,
            raw_status,
            metadata,
            serde_json::json!({"parameter_code": parameter_code, "source_hour": hour_text}),
        )?;
    }
    for (column, status_column, suffix, description, metadata_column) in [
        (
            "Maxima",
            "MaximaStatus",
            "maximum",
            "monthly maximum",
            Some("DiaMaxima"),
        ),
        (
            "Minima",
            "MinimaStatus",
            "minimum",
            "monthly minimum",
            Some("DiaMinima"),
        ),
        ("Media", "MediaStatus", "mean", "monthly mean", None),
        ("Total", "TotalStatus", "total", "monthly total", None),
        (
            "NumDiasDeChuva",
            "NumDiasDeChuvaStatus",
            "rain_days",
            "monthly number of rainy days",
            None,
        ),
    ] {
        let unit = if suffix == "rain_days" {
            "days".to_owned()
        } else {
            parameter.unit.clone()
        };
        let statistic = if suffix == "rain_days" {
            "count"
        } else {
            suffix
        };
        let info = VariableInfo {
            code: format!("ana_climate_p{parameter_code}_h{hour_code}_monthly_{suffix}"),
            unit,
            interval: "month".to_owned(),
            statistic: statistic.to_owned(),
            description: format!("{} at {hour_text}, {description}", parameter.description),
            product: CLIMATE_PRODUCT.to_owned(),
            time_basis: "source_wall_time".to_owned(),
            source_column: column.to_owned(),
        };
        let mut dimensions =
            serde_json::json!({"parameter_code": parameter_code, "source_hour": hour_text});
        if let Some(metadata_column) = metadata_column {
            dimensions["source_extreme_day"] = serde_json::Value::String(
                field(record, columns, metadata_column).trim().to_owned(),
            );
        }
        emit_value(
            state,
            info,
            consistency,
            consistency_label,
            &format!("{}T{hour_text}", month_date.format("%Y-%m-%d")),
            &format!("{raw_date} {raw_hour}"),
            month_date,
            month_end,
            field(record, columns, column),
            field(record, columns, status_column),
            metadata,
            dimensions,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_stage_or_discharge_row(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    row_number: u64,
    discharge: bool,
) -> Result<()> {
    let (product, family, measurement_code, measurement_label, unit, source_prefix) = if discharge {
        let method = field(record, columns, "MetodoObtencaoVazoes").trim();
        let label = metadata
            .discharge_methods
            .get(method)
            .context("ANA discharge row has an unknown or missing method code")?
            .clone();
        (
            DISCHARGE_PRODUCT,
            "discharge",
            method,
            label,
            "m3/s",
            "Vazao",
        )
    } else {
        let method = field(record, columns, "TipoMedicaoCotas").trim();
        let label = metadata
            .stage_measurement_types
            .get(method)
            .context("ANA stage row has an unknown or missing measurement type")?
            .clone();
        (STAGE_PRODUCT, "stage", method, label, "cm", "Cota")
    };
    let daily_mode = field(record, columns, "MediaDiaria").trim();
    let daily_mode_label = metadata
        .daily_modes
        .get(daily_mode)
        .context("ANA level or flow row has an unknown or missing MediaDiaria code")?
        .clone();
    let raw_hour = field_any(record, columns, &["Hora", "hora"]).trim();
    let hour = if raw_hour.is_empty() {
        None
    } else {
        Some(
            chrono::NaiveTime::parse_from_str(raw_hour, "%H:%M")
                .with_context(|| format!("invalid ANA source hour in row {row_number}"))?,
        )
    };
    let hour_text = hour.map(|value| value.format("%H:%M").to_string());
    let hour_code = hour.map_or_else(
        || "none".to_owned(),
        |value| value.format("%H%M").to_string(),
    );
    let time_basis = if hour.is_some() {
        "source_wall_time"
    } else {
        "date_only"
    };
    let observed_at = hour_text.as_ref().map_or_else(
        || month_date.format("%Y-%m-%d").to_string(),
        |hour| format!("{}T{hour}", month_date.format("%Y-%m-%d")),
    );
    let month_end = month_end(month_date)?;
    let identity = if discharge {
        format!("method{measurement_code}_md{daily_mode}_h{hour_code}")
    } else {
        format!("type{measurement_code}_md{daily_mode}_h{hour_code}")
    };
    let daily_code = format!("ana_{family}_{identity}_daily");
    let mut dimensions = serde_json::json!({
        "media_diaria_code": daily_mode,
        "media_diaria": daily_mode_label,
        "source_hour": hour_text,
    });
    if discharge {
        dimensions["method_code"] = serde_json::Value::String(measurement_code.to_owned());
        dimensions["method"] = serde_json::Value::String(measurement_label.clone());
    } else {
        dimensions["measurement_type_code"] =
            serde_json::Value::String(measurement_code.to_owned());
        dimensions["measurement_type"] = serde_json::Value::String(measurement_label.clone());
    }
    for day in 1..=31 {
        let value_column = format!("{source_prefix}{day:02}");
        let status_column = format!("{source_prefix}{day:02}Status");
        let raw_value = field(record, columns, &value_column);
        let raw_status = field(record, columns, &status_column);
        let date = match month_date.with_day(day) {
            Some(date) => date,
            None => {
                omit_invalid_calendar_day(state, product, raw_value, raw_status, metadata)?;
                continue;
            }
        };
        let info = VariableInfo {
            code: daily_code.clone(),
            unit: unit.to_owned(),
            interval: "day".to_owned(),
            statistic: if daily_mode == "1" {
                "daily_mean".to_owned()
            } else {
                "reading".to_owned()
            },
            description: format!(
                "Daily {family} ({measurement_label}; {daily_mode_label}; hour {hour_code})"
            ),
            product: product.to_owned(),
            time_basis: time_basis.to_owned(),
            source_column: format!("{source_prefix}NN (calendar day)"),
        };
        let mut row_dimensions = dimensions.clone();
        row_dimensions["source_hour"] = hour_text
            .as_ref()
            .map(|value| serde_json::Value::String(value.clone()))
            .unwrap_or(serde_json::Value::Null);
        emit_value(
            state,
            info,
            consistency,
            consistency_label,
            &format!(
                "{}{}",
                date.format("%Y-%m-%d"),
                hour_text
                    .as_ref()
                    .map_or_else(String::new, |hour| format!("T{hour}"))
            ),
            &format!("{raw_date} {raw_hour}; day {day:02}"),
            date,
            date,
            raw_value,
            raw_status,
            metadata,
            row_dimensions,
        )?;
    }
    for (column, suffix, description, source_day) in [
        ("Maxima", "maximum", "monthly maximum", Some("DiaMaxima")),
        ("Minima", "minimum", "monthly minimum", Some("DiaMinima")),
        ("Media", "mean", "monthly mean", None),
    ] {
        let mut row_dimensions = dimensions.clone();
        if let Some(day_column) = source_day {
            row_dimensions["source_extreme_day"] =
                serde_json::Value::String(field(record, columns, day_column).trim().to_owned());
        }
        let info = VariableInfo {
            code: format!("ana_{family}_{identity}_monthly_{suffix}"),
            unit: unit.to_owned(),
            interval: "month".to_owned(),
            statistic: suffix.to_owned(),
            description: format!(
                "Monthly {description} ({measurement_label}; {daily_mode_label}; hour {hour_code})"
            ),
            product: product.to_owned(),
            time_basis: time_basis.to_owned(),
            source_column: column.to_owned(),
        };
        emit_value(
            state,
            info,
            consistency,
            consistency_label,
            &observed_at,
            &format!("{raw_date} {raw_hour}"),
            month_date,
            month_end,
            field(record, columns, column),
            field(record, columns, &format!("{column}Status")),
            metadata,
            row_dimensions,
        )?;
    }
    emit_annual_mean(
        state,
        record,
        columns,
        metadata,
        consistency,
        consistency_label,
        raw_date,
        month_date,
        product,
        family,
        unit,
        &measurement_label,
        &daily_mode_label,
        &identity,
        &observed_at,
        month_end,
        time_basis,
        &dimensions,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_annual_mean(
    state: &mut ParseState<'_>,
    record: &StringRecord,
    columns: &HashMap<String, usize>,
    metadata: &SourceMetadata,
    consistency: &str,
    consistency_label: &str,
    raw_date: &str,
    month_date: NaiveDate,
    product: &str,
    family: &str,
    unit: &str,
    measurement_label: &str,
    daily_mode_label: &str,
    identity: &str,
    observed_at: &str,
    month_end: NaiveDate,
    time_basis: &str,
    dimensions: &serde_json::Value,
) -> Result<()> {
    let raw_value = field(record, columns, "MediaAnual");
    let raw_status = field(record, columns, "MediaAnualStatus");
    let status_label = validate_status(raw_status, metadata)?;
    if raw_value.trim().is_empty() {
        return Ok(());
    }
    let code = format!("ana_{family}_{identity}_annual_mean_reported");
    if state
        .variable_filter
        .is_some_and(|filter| !filter.contains(&code))
    {
        return Ok(());
    }
    let value = parse_value(raw_value)?;
    let key = format!("{product}|{code}|{consistency}|{observed_at}");
    let status = raw_status.trim().to_owned();
    if let Some((previous, previous_status)) = state.annual_values.get(&key) {
        ensure!(
            *previous == value && previous_status == &status,
            "ANA annual mean repeated across monthly rows has conflicting values or statuses; import stopped"
        );
        return Ok(());
    }
    state.annual_values.insert(key, (value, status.clone()));
    let info = VariableInfo {
        code,
        unit: unit.to_owned(),
        interval: "month".to_owned(),
        statistic: "annual_mean_reported".to_owned(),
        description: format!(
            "Annual mean {family} as reported for a source month ({measurement_label}; {daily_mode_label})"
        ),
        product: product.to_owned(),
        time_basis: time_basis.to_owned(),
        source_column: "MediaAnual".to_owned(),
    };
    let mut annual_dimensions = dimensions.clone();
    annual_dimensions["aggregation_year"] = serde_json::json!(month_date.year());
    annual_dimensions["source_reporting_month"] =
        serde_json::Value::String(month_date.format("%Y-%m").to_string());
    annual_dimensions["source_status"] = serde_json::Value::String(status);
    annual_dimensions["source_status_label"] = status_label
        .map(serde_json::Value::String)
        .unwrap_or(serde_json::Value::Null);
    emit_value(
        state,
        info,
        consistency,
        consistency_label,
        observed_at,
        &format!("{raw_date}; annual mean reported for {}", month_date.year()),
        month_date,
        month_end,
        raw_value,
        raw_status,
        metadata,
        annual_dimensions,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_value(
    state: &mut ParseState<'_>,
    info: VariableInfo,
    consistency: &str,
    consistency_label: &str,
    observed_at: &str,
    source_time: &str,
    period_start: NaiveDate,
    period_end: NaiveDate,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
    dimensions: serde_json::Value,
) -> Result<()> {
    emit_value_with_identity(
        state,
        info,
        consistency,
        consistency_label,
        observed_at,
        source_time,
        period_start,
        period_end,
        raw_value,
        raw_status,
        metadata,
        dimensions,
        "",
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_value_with_identity(
    state: &mut ParseState<'_>,
    info: VariableInfo,
    consistency: &str,
    consistency_label: &str,
    observed_at: &str,
    source_time: &str,
    period_start: NaiveDate,
    period_end: NaiveDate,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
    mut dimensions: serde_json::Value,
    source_record_key: &str,
    status_variants: Option<&[String]>,
) -> Result<()> {
    if let Some(variants) = status_variants {
        for status in variants {
            validate_status(status, metadata)?;
        }
    }
    let scalar_status = match status_variants {
        Some([status]) => Some(status.as_str()),
        Some(_) => None,
        None => Some(raw_status),
    };
    let status_label = scalar_status
        .map(|status| validate_status(status, metadata))
        .transpose()?
        .flatten();
    if state
        .variable_filter
        .is_some_and(|filter| !filter.contains(&info.code))
    {
        return Ok(());
    }
    let value = parse_value(raw_value)?;
    state.summary.variables.insert(info.code.clone());
    let cache_key = format!(
        "{}|{}|{}|{}|{}",
        info.code, info.product, consistency, info.interval, info.time_basis
    );
    if !state.series.contains_key(&cache_key) {
        let mapping = serde_json::json!({
            "product": info.product,
            "source_column": info.source_column,
            "time_basis": info.time_basis,
            "source_record_key": match info.product.as_str() {
                SUMMARY_PRODUCT => "NumMedicao",
                SEDIMENT_PRODUCT => "NumMedicao, Data, Hora",
                WATER_QUALITY_PRODUCT => "NumMedicao, PosHorizColeta, PosVertColeta, Profundidade",
                _ => "",
            }
        })
        .to_string();
        db::seed_variable(
            state.connection,
            &info.code,
            &info.unit,
            &info.interval,
            &info.statistic,
            &info.description,
            &mapping,
        )?;
        let series_id = db::ensure_series_for(
            state.connection,
            state.station_id,
            &info.product,
            &info.code,
            &info.interval,
            &info.statistic,
            consistency,
            &info.time_basis,
        )?;
        let start = match state.start_spec {
            StartSpec::Date(date) => date,
            StartSpec::Latest => {
                let latest = db::latest_for_series_identity(
                    state.connection,
                    PROVIDER,
                    STATION_TYPE,
                    state.station_code,
                    &info.product,
                    &info.code,
                    &info.interval,
                    &info.statistic,
                    consistency,
                    &info.time_basis,
                )?
                .with_context(|| {
                    format!(
                        "--start latest has no successful ANA synchronization state for {}/{}",
                        state.station_code, info.code
                    )
                })?;
                checkpoint_date(&latest)?
            }
        };
        ensure!(
            start <= state.end,
            "resolved ANA latest boundary {start} is after requested end {}",
            state.end
        );
        let resolved_key = format!(
            "{}/{}/consistency={}",
            state.station_code, info.code, consistency
        );
        state
            .summary
            .resolved_starts
            .insert(resolved_key, start.format("%Y-%m-%d").to_string());
        state.series.insert(
            cache_key.clone(),
            SeriesState {
                info: info.clone(),
                id: series_id,
                start,
            },
        );
    }
    let series = state.series.get(&cache_key).expect("series was registered");
    let id = series.id;
    let start = series.start;
    let _identity = (&series.info.interval, &series.info.statistic);
    let stream_key = format!(
        "{}/{} consistency={}",
        state.station_code, info.code, consistency
    );
    let stream = state.summary.streams.entry(stream_key).or_default();
    let available_through = period_end.format("%Y-%m-%d").to_string();
    if stream
        .available_through
        .as_ref()
        .is_none_or(|current| available_through > *current)
    {
        stream.available_through = Some(available_through);
    }
    if period_start >= start && period_end <= state.end {
        stream.requested_rows += 1;
    }
    let range = state.summary.coverage.entry(id).or_default();
    if range
        .first
        .as_ref()
        .is_none_or(|current| observed_at < current.as_str())
    {
        range.first = Some(observed_at.to_owned());
    }
    if range
        .last
        .as_ref()
        .is_none_or(|current| observed_at > current.as_str())
    {
        range.last = Some(observed_at.to_owned());
    }
    range.rows += 1;
    update_actual_range(state.summary, observed_at);
    if period_start >= start && period_end <= state.end {
        let checked = state
            .summary
            .checked
            .entry(id)
            .or_insert_with(|| (start.format("%Y-%m-%d").to_string(), observed_at.to_owned()));
        if observed_at > checked.1.as_str() {
            checked.1 = observed_at.to_owned();
        }
        dimensions["source_status"] = scalar_status
            .map(|status| serde_json::Value::String(status.trim().to_owned()))
            .unwrap_or(serde_json::Value::Null);
        dimensions["source_status_label"] = status_label
            .map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Null);
        if let Some(variants) = status_variants {
            dimensions["source_status_variants"] = serde_json::Value::Array(
                variants
                    .iter()
                    .map(|status| {
                        serde_json::json!({
                            "code": status,
                            "label": validate_status(status, metadata).ok().flatten(),
                        })
                    })
                    .collect(),
            );
        }
        dimensions["consistency_code"] = serde_json::Value::String(consistency.to_owned());
        dimensions["consistency_label"] = serde_json::Value::String(consistency_label.to_owned());
        let row = StagedObservation {
            series_id: id,
            observed_at: observed_at.to_owned(),
            source_record_key: source_record_key.to_owned(),
            source_time: source_time.to_owned(),
            time_basis: series.info.time_basis.clone(),
            value,
            source_value: raw_value.to_owned(),
            source_unit: series.info.unit.clone(),
            quality_flags: serde_json::to_string(&dimensions)?,
            request_id: state.request_id.to_owned(),
            imported_at: db::now_text(),
        };
        state.staged.push(row);
        if state.staged.len() >= STAGE_BATCH_ROWS {
            db::stage_batch(state.connection, &state.staged)?;
            state.staged.clear();
        }
    }
    Ok(())
}

fn validate_status<'a>(
    raw_status: &'a str,
    metadata: &'a SourceMetadata,
) -> Result<Option<String>> {
    if raw_status.trim().is_empty() {
        return Ok(None);
    }
    metadata
        .statuses
        .get(raw_status.trim())
        .cloned()
        .map(Some)
        .context("ANA CSV contains an unknown status code")
}

fn omit_invalid_calendar_day(
    state: &mut ParseState<'_>,
    product: &str,
    raw_value: &str,
    raw_status: &str,
    metadata: &SourceMetadata,
) -> Result<()> {
    validate_status(raw_status, metadata)?;
    if !raw_value.trim().is_empty() {
        state.summary.counts.rejected += 1;
        *state
            .summary
            .invalid_calendar_daily_values
            .entry(product.to_owned())
            .or_default() += 1;
    }
    Ok(())
}

fn parse_value(raw_value: &str) -> Result<Option<f64>> {
    let value = raw_value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let normalized = value.replace(',', ".");
    let parsed = normalized
        .parse::<f64>()
        .with_context(|| "ANA source contains a nonnumeric measurement")?;
    ensure!(parsed.is_finite(), "ANA source measurement is not finite");
    Ok(Some(parsed))
}

fn month_end(month: NaiveDate) -> Result<NaiveDate> {
    month
        .checked_add_months(chrono::Months::new(1))
        .and_then(|next| next.pred_opt())
        .context("could not calculate the end of an ANA source month")
}

fn checkpoint_date(value: &str) -> Result<NaiveDate> {
    let date = value
        .get(..10)
        .context("ANA synchronization boundary is not a date or source-wall timestamp")?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .with_context(|| format!("invalid ANA synchronization boundary {value:?}"))
}

fn update_actual_range(summary: &mut ParseSummary, value: &str) {
    if summary
        .actual_start
        .as_ref()
        .is_none_or(|current| value < current.as_str())
    {
        summary.actual_start = Some(value.to_owned());
    }
    if summary
        .actual_end
        .as_ref()
        .is_none_or(|current| value > current.as_str())
    {
        summary.actual_end = Some(value.to_owned());
    }
}

fn station_warnings(
    station_code: &str,
    mode: &str,
    start_spec: StartSpec,
    end: NaiveDate,
    summary: &ParseSummary,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let no_coverage = summary
        .streams
        .iter()
        .filter(|(_, coverage)| coverage.requested_rows == 0)
        .map(|(stream, _)| stream.clone())
        .collect::<Vec<_>>();
    if !no_coverage.is_empty() {
        warnings.push(format!(
            "ANA station {station_code}: no source rows overlapped the requested interval for {} selected series; no checkpoint advanced for them. Examples: {}",
            no_coverage.len(),
            no_coverage.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    let stale = summary
        .streams
        .iter()
        .filter_map(|(stream, coverage)| {
            let through = coverage.available_through.as_deref()?;
            checkpoint_date(through)
                .ok()
                .filter(|date| *date < end)
                .map(|_| format!("{stream} through {through}"))
        })
        .collect::<Vec<_>>();
    if !stale.is_empty() {
        warnings.push(format!(
            "ANA station {station_code}: public archive coverage ends before requested end {end} for {} selected series; imported checkpoints stop at each latest verified period. This can reflect publication lag or ended station reporting. Examples: {}",
            stale.len(),
            stale.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    if mode.eq_ignore_ascii_case("incremental") {
        let mut long_streams = Vec::new();
        match start_spec {
            StartSpec::Date(start) => {
                let days = end.signed_duration_since(start).num_days();
                if days > 60 {
                    long_streams.extend(
                        summary
                            .streams
                            .keys()
                            .map(|stream| format!("{stream} ({days} days)")),
                    );
                }
            }
            StartSpec::Latest => {
                for (stream, start) in &summary.resolved_starts {
                    let Some((station, rest)) = stream.split_once('/') else {
                        continue;
                    };
                    if station != station_code {
                        continue;
                    }
                    let Ok(start) = NaiveDate::parse_from_str(start, "%Y-%m-%d") else {
                        continue;
                    };
                    let days = end.signed_duration_since(start).num_days();
                    if days > 60 {
                        long_streams.push(format!("{station}/{rest} ({days} days)"));
                    }
                }
            }
        }
        if !long_streams.is_empty() {
            warnings.push(format!(
                "ANA incremental request spans more than 60 elapsed days for {} selected series; retrieval may be large. Examples: {}",
                long_streams.len(),
                long_streams.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    warnings
}

fn add_counts(total: &mut ImportCounts, current: &ImportCounts) {
    total.parsed_rows += current.parsed_rows;
    total.inserted += current.inserted;
    total.updated += current.updated;
    total.missing += current.missing;
    total.rejected += current.rejected;
    total.fetched_bytes += current.fetched_bytes;
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    use chrono::{NaiveDate, Utc};
    use csv::WriterBuilder;
    use rusqlite::Connection;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    use super::*;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn fresh_path(suffix: &str) -> PathBuf {
        let count = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        fs::create_dir_all(&runs).unwrap();
        runs.join(format!(
            "ana-test-{}-{nanos}-{count}.{suffix}",
            std::process::id()
        ))
    }

    fn test_db() -> (Connection, PathBuf, String) {
        let path = fresh_path("sqlite");
        let connection = db::open(&path).unwrap();
        db::register_provider(&connection, PROVIDER, "ANA", "https://www.gov.br/ana/").unwrap();
        let request_id = db::request_id();
        db::create_request(
            &connection,
            &request_id,
            PROVIDER,
            STATION_TYPE,
            "[\"737039\"]",
            "[\"all\"]",
            "historical",
            "1975-01-01",
            "2026-12-31",
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        (connection, path, request_id)
    }

    fn remove_test_db(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    fn apply_parsed_archive(
        connection: &mut Connection,
        request_id: &str,
        manifest_id: i64,
        parsed: ParseSummary,
    ) -> Result<ImportCounts> {
        let coverage = parsed
            .coverage
            .into_iter()
            .filter_map(|(series_id, range)| {
                Some(Coverage {
                    series_id,
                    first_at: range.first?,
                    last_at: range.last?,
                    rows: range.rows,
                })
            })
            .collect::<Vec<_>>();
        let checked = parsed
            .checked
            .into_iter()
            .map(
                |(series_id, (requested_start, checked_through))| CheckedCoverage {
                    series_id,
                    requested_start,
                    checked_through,
                },
            )
            .collect::<Vec<_>>();
        db::apply_staged_import(
            connection,
            request_id,
            manifest_id,
            &parsed.counts,
            &coverage,
            &checked,
            parsed.actual_start.as_deref(),
            parsed.actual_end.as_deref(),
        )
    }

    fn mock_server(responses: Vec<(usize, Vec<u8>)>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for (declared_size, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared_size}\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        (format!("http://{address}/probe"), server)
    }

    fn mock_catalog_server(
        responses: Vec<Vec<u8>>,
    ) -> (String, thread::JoinHandle<Vec<Vec<String>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut request_headers = Vec::new();
            for body in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let size = stream.read(&mut chunk).unwrap();
                    if size == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..size]);
                }
                let text = String::from_utf8_lossy(&request);
                let names = text
                    .lines()
                    .skip(1)
                    .take_while(|line| !line.is_empty())
                    .filter_map(|line| {
                        line.split_once(':')
                            .map(|(name, _)| name.to_ascii_lowercase())
                    })
                    .collect::<Vec<_>>();
                request_headers.push(names);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
            request_headers
        });
        (format!("http://{address}/"), server)
    }

    fn write_archive(entries: &[(&str, &[u8])]) -> PathBuf {
        let path = fresh_path("zip");
        let file = File::create(&path).unwrap();
        let mut archive = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            archive.start_file(*name, options).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap();
        path
    }

    fn rain_csv(rows: &[(String, String, u8, u8, f64)]) -> Vec<u8> {
        let source = decode_csv(include_bytes!("../tests/fixtures/ana-737039-chuvas.csv")).unwrap();
        let (offset, _) = parse_preamble(&source, CsvKind::Rain).unwrap();
        let mut reader = ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .from_reader(&source.as_bytes()[offset..]);
        let headers = reader.headers().unwrap().clone();
        let base = reader.records().next().unwrap().unwrap();
        let columns = index_headers(&headers).unwrap();
        let preamble = source[..offset].to_owned();
        let mut writer = WriterBuilder::new().delimiter(b';').from_writer(Vec::new());
        writer.write_record(&headers).unwrap();
        for (date, consistency, measurement_type, day, value) in rows {
            let mut fields = base.iter().map(str::to_owned).collect::<Vec<_>>();
            fields[columns["EstacaoCodigo"]] = "737039".to_owned();
            fields[columns["NivelConsistencia"]] = consistency.clone();
            fields[columns["Data"]] = date.clone();
            fields[columns["TipoMedicaoChuvas"]] = measurement_type.to_string();
            fields[columns["TotalAnual"]].clear();
            fields[columns["TotalAnualStatus"]] = "0".to_owned();
            for current_day in 1..=31 {
                fields[columns[&format!("Chuva{current_day:02}")]].clear();
                fields[columns[&format!("Chuva{current_day:02}Status")]].clear();
            }
            fields[columns[&format!("Chuva{day:02}")]] = value.to_string();
            fields[columns[&format!("Chuva{day:02}Status")]] = "1".to_owned();
            for (name, value) in [
                ("Maxima", ""),
                ("Total", ""),
                ("DiaMaxima", ""),
                ("NumDiasDeChuva", ""),
                ("MaximaStatus", ""),
                ("TotalStatus", ""),
                ("NumDiasDeChuvaStatus", ""),
            ] {
                fields[columns[name]] = value.to_owned();
            }
            writer.write_record(&fields).unwrap();
        }
        let body = writer.into_inner().unwrap();
        let mut output = preamble.into_bytes();
        output.extend_from_slice(&body);
        output
    }

    fn stage_archive(
        connection: &mut Connection,
        request_id: &str,
        path: &Path,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<ParseSummary> {
        stage_archive_for(connection, request_id, path, "737039", start, end)
    }

    fn stage_archive_for(
        connection: &mut Connection,
        request_id: &str,
        path: &Path,
        station_code: &str,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<ParseSummary> {
        let size = fs::metadata(path)?.len();
        parse_archive(
            connection,
            path,
            size,
            request_id,
            station_code,
            None,
            StartSpec::Date(start),
            end,
            None,
        )
    }

    #[test]
    fn parses_verified_public_rain_and_climate_excerpts_with_distinct_time_bases() {
        let (mut connection, database_path, request_id) = test_db();
        let rain = include_bytes!("../tests/fixtures/ana-737039-chuvas.csv");
        let climate = include_bytes!("../tests/fixtures/ana-737039-clima.csv");
        let archive = write_archive(&[("737039_Chuvas.csv", rain), ("737039_Clima.csv", climate)]);
        let summary = stage_archive(
            &mut connection,
            &request_id,
            &archive,
            NaiveDate::from_ymd_opt(1900, 1, 1).unwrap(),
            Utc::now().date_naive(),
        )
        .unwrap();
        assert_eq!(summary.counts.parsed_rows, 9);
        assert!(summary.variables.contains("ana_rain_type1_monthly_total"));
        assert!(
            summary
                .variables
                .contains("ana_rain_type1_annual_total_reported")
        );
        assert!(
            summary
                .variables
                .contains("ana_climate_p11_h0700_monthly_maximum")
        );

        let rain_row: (Option<f64>, String, String, String) = connection
            .query_row(
                "SELECT s.value, s.time_basis, s.source_time, s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_rain_type1_daily' AND s.observed_at='1984-05-01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(rain_row.0, Some(0.0));
        assert_eq!(rain_row.1, "date_only");
        assert_eq!(rain_row.2, "01/05/1984; day 01");
        assert!(rain_row.3.contains("\"measurement_type_code\":\"1\""));
        assert!(rain_row.3.contains("\"source_status\":\"0\""));
        assert!(!rain_row.2.contains('T'));

        let rain_month: f64 = connection
            .query_row(
                "SELECT s.value FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_rain_type1_monthly_total' AND s.observed_at='1984-05-01'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rain_month, 80.0);

        let climate_row: (Option<f64>, String, String, String) = connection
            .query_row(
                "SELECT s.value, s.time_basis, s.source_time, s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_climate_p11_h0700_daily'
                   AND s.observed_at='1978-12-01T07:00'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(climate_row.0, Some(35.5));
        assert_eq!(climate_row.1, "source_wall_time");
        assert_eq!(climate_row.2, "01/12/1978 07:00; day 01");
        assert!(climate_row.3.contains("\"source_status\":\"0\""));
        assert!(!climate_row.2.ends_with('Z'));

        let climate_month: f64 = connection
            .query_row(
                "SELECT s.value FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_climate_p11_h0700_monthly_maximum'
                   AND s.observed_at='1978-12-01T07:00'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(climate_month, 36.3);

        let climate_series: u64 = connection
            .query_row(
                "SELECT count(DISTINCT variable_code) FROM series WHERE product=?1",
                [CLIMATE_PRODUCT],
                |row| row.get(0),
            )
            .unwrap();
        assert!(climate_series >= 7);
        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn parses_verified_stage_and_discharge_excerpts_without_collapsing_dimensions() {
        let (mut connection, database_path, request_id) = test_db();
        let cotas = include_bytes!("../tests/fixtures/ana-74100000-cotas.csv");
        let vazoes = include_bytes!("../tests/fixtures/ana-74100000-vazoes.csv");
        let archive = write_archive(&[
            ("74100000_Cotas.csv", cotas),
            ("74100000_Vazoes.csv", vazoes),
        ]);
        let summary = stage_archive_for(
            &mut connection,
            &request_id,
            &archive,
            "74100000",
            NaiveDate::from_ymd_opt(1965, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
        )
        .unwrap();
        let annual_code = "ana_stage_type1_md1_hnone_annual_mean_reported";
        assert!(summary.variables.contains(annual_code));
        assert!(
            summary
                .variables
                .contains("ana_stage_type1_md0_h1700_daily")
        );
        assert!(
            summary
                .variables
                .contains("ana_discharge_method1_md1_hnone_monthly_mean")
        );

        let annual: Vec<(String, Option<f64>, String)> = connection
            .prepare(
                "SELECT s.observed_at,s.value,s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code=?1 ORDER BY s.observed_at",
            )
            .unwrap()
            .query_map([annual_code], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(annual.len(), 3);
        assert_eq!(annual[0].0, "1965-01-01");
        assert_eq!(annual[0].1, Some(244.0));
        assert!(annual[0].2.contains("\"aggregation_year\":1965"));
        assert_eq!(annual[1].0, "1965-11-01");
        assert_eq!(annual[1].1, Some(0.0));
        assert!(annual[1].2.contains("\"source_status\":\"0\""));
        assert_eq!(annual[2].0, "1965-12-01");
        assert_eq!(annual[2].1, Some(244.0));
        assert!(
            annual[2]
                .2
                .contains("\"source_reporting_month\":\"1965-12\"")
        );
        assert!(summary.warnings.iter().any(|warning| {
            warning.contains("nonempty daily fields") && warning.contains(STAGE_PRODUCT)
        }));

        let stage_monthly: (Option<f64>, String, String) = connection
            .query_row(
                "SELECT s.value,r.variable_code,s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_stage_type1_md1_hnone_monthly_mean'
                   AND r.consistency='1' AND s.observed_at='1965-01-01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(stage_monthly.0, Some(123.0));
        assert_eq!(stage_monthly.1, "ana_stage_type1_md1_hnone_monthly_mean");
        assert!(stage_monthly.2.contains("\"measurement_type_code\":\"1\""));

        let flow_monthly: (Option<f64>, String) = connection
            .query_row(
                "SELECT s.value,s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_discharge_method1_md1_hnone_monthly_mean'
                   AND r.consistency='2' AND s.observed_at='2023-12-01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(flow_monthly.0, Some(3107.69));
        assert!(flow_monthly.1.contains("\"method_code\":\"1\""));

        let hourly_stage: (Option<f64>, String, String, String) = connection
            .query_row(
                "SELECT s.value,s.time_basis,s.source_time,s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_stage_type1_md0_h1700_daily'
                   AND s.observed_at='2026-05-01T17:00'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(hourly_stage.0, Some(124.0));
        assert_eq!(hourly_stage.1, "source_wall_time");
        assert!(hourly_stage.2.contains("17:00; day 01"));
        assert!(hourly_stage.3.contains("\"measurement_type_code\":\"1\""));

        let flow: (Option<f64>, String, String, String) = connection
            .query_row(
                "SELECT s.value,s.time_basis,s.source_time,s.quality_flags
                 FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_discharge_method1_md1_hnone_daily'
                   AND r.consistency='2' AND s.observed_at='2023-12-01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(flow.0, Some(4988.552));
        assert_eq!(flow.1, "date_only");
        assert!(!flow.2.contains('T'));
        assert!(flow.3.contains("\"consistency_code\":\"2\""));

        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn parses_real_discharge_summary_sediment_and_quality_measurement_excerpts() {
        let (mut connection, database_path, request_id) = test_db();
        let summary = include_bytes!("../tests/fixtures/ana-74100000-resumodescarga.csv");
        let sediment = include_bytes!("../tests/fixtures/ana-74100000-sedimentos.csv");
        let quality = include_bytes!("../tests/fixtures/ana-74100000-qualagua.csv");
        let archive = write_archive(&[
            ("74100000_ResumoDescarga.csv", summary),
            ("74100000_Sedimentos.csv", sediment),
            ("74100000_QualAgua.csv", quality),
        ]);
        let parsed = parse_archive(
            &mut connection,
            &archive,
            fs::metadata(&archive).unwrap().len(),
            &request_id,
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(parsed.counts.parsed_rows, 11);
        assert_eq!(parsed.counts.rejected, 1);
        assert!(parsed.variables.contains("ana_resumodescarga_vazao"));
        assert!(
            parsed
                .variables
                .contains("ana_sedimentos_concentracaomatsuspensao")
        );
        assert!(
            parsed
                .variables
                .contains("ana_qualagua_condutividadeespecifica")
        );
        assert!(parsed.warnings.iter().any(|warning| {
            warning.contains("CondutividadeEspecifica") && warning.contains("unit_unverified")
        }));

        let summary_row: (String, String, Option<f64>, String, String) = connection
            .query_row(
                "SELECT o.source_record_key,o.time_basis,o.value,o.source_unit,o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_resumodescarga_vazao'
                   AND o.source_record_key='measurement=270'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(summary_row.0, "measurement=270");
        assert_eq!(summary_row.1, "source_wall_time");
        assert_eq!(summary_row.2, Some(675.0));
        assert_eq!(summary_row.3, "m3/s");
        let summary_flags: serde_json::Value = serde_json::from_str(&summary_row.4).unwrap();
        assert_eq!(summary_flags["meter_code"], "4");
        assert_eq!(summary_flags["meter_label"], "ADCP RiverRay de 600 kHz");

        let summary_same_time: Vec<String> = connection
            .prepare(
                "SELECT o.source_record_key FROM temp.staged_observation o
                 JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_resumodescarga_vazao'
                   AND s.consistency='2' AND o.observed_at='2018-02-23T10:53'
                 ORDER BY o.source_record_key",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(summary_same_time, ["measurement=233", "measurement=234"]);

        let sediment_discharge: (String, Option<f64>, String, String) = connection
            .query_row(
                "SELECT o.source_record_key,o.value,o.source_time,o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_sedimentos_cota'
                   AND o.observed_at='2026-03-18T15:23'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            sediment_discharge.0,
            "measurement=1;sample=2026-03-18T16:35"
        );
        assert_eq!(sediment_discharge.1, Some(175.0));
        assert!(sediment_discharge.2.contains("15:23"));
        let discharge_flags: serde_json::Value =
            serde_json::from_str(&sediment_discharge.3).unwrap();
        assert_eq!(
            discharge_flags["measurement_time_context"],
            "corresponding_liquid_discharge"
        );
        assert_eq!(
            discharge_flags["sediment_sample_observed_at"],
            "2026-03-18T16:35"
        );

        let sediment_sample_level: (Option<f64>, String) = connection
            .query_row(
                "SELECT o.value,o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_sedimentos_cotademedicao'
                   AND o.observed_at='2026-03-18T16:35'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(sediment_sample_level.0, Some(169.0));
        let sample_level_flags: serde_json::Value =
            serde_json::from_str(&sediment_sample_level.1).unwrap();
        assert_eq!(
            sample_level_flags["measurement_time_context"],
            "sediment_sample"
        );
        assert_eq!(
            sample_level_flags["corresponding_discharge_observed_at"],
            "2026-03-18T15:23"
        );

        let sediment_same_time_count: i64 = connection
            .query_row(
                "SELECT count(DISTINCT o.source_record_key)
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_sedimentos_cota'
                   AND o.observed_at='1998-07-22T07:00'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sediment_same_time_count, 2);

        let sediment_row: (String, Option<f64>, String, String) = connection
            .query_row(
                "SELECT o.source_record_key,o.value,o.source_value,o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_sedimentos_temperaturadaagua'
                   AND o.observed_at='2022-08-23T11:32'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(sediment_row.0, "measurement=2;sample=2022-08-23T11:32");
        assert_eq!(sediment_row.1, None);
        assert_eq!(sediment_row.2, "");
        let sediment_flags: serde_json::Value = serde_json::from_str(&sediment_row.3).unwrap();
        assert_eq!(sediment_flags["source_cell_ambiguous"], true);
        assert_eq!(
            sediment_flags["source_value_variants"],
            serde_json::json!(["", "0,0"])
        );

        let unaffected_sediment: Vec<(String, String)> = connection
            .prepare(
                "SELECT s.variable_code,o.quality_flags FROM temp.staged_observation o
                 JOIN series s ON s.series_id=o.series_id
                 WHERE o.source_record_key='measurement=2;sample=2022-08-23T11:32'
                   AND o.observed_at='2022-08-23T11:32'
                   AND s.variable_code IN (
                       'ana_sedimentos_concentracaodaamostraextra',
                       'ana_sedimentos_condutividadeeletrica'
                   ) ORDER BY s.variable_code",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(unaffected_sediment.len(), 2);
        for (_, flags) in unaffected_sediment {
            let flags: serde_json::Value = serde_json::from_str(&flags).unwrap();
            assert!(flags["source_cell_ambiguous"].is_null());
            assert!(flags["source_value_variants"].is_null());
        }

        let quality_row: (String, Option<f64>, String, String) = connection
            .query_row(
                "SELECT o.source_record_key,o.value,o.source_unit,o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_qualagua_ph'
                   AND o.observed_at='2024-08-20T15:00'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(quality_row.1, Some(7.3));
        assert_eq!(quality_row.2, "no_unit");
        let quality_key: serde_json::Value = serde_json::from_str(&quality_row.0).unwrap();
        assert_eq!(quality_key["measurement_number"], "2");
        assert_eq!(quality_key["horizontal_collection_position"], "6");
        assert_eq!(quality_key["vertical_collection_position"], "2");
        assert_eq!(quality_key["depth"], "0.5");
        let quality_flags: serde_json::Value = serde_json::from_str(&quality_row.3).unwrap();
        assert_eq!(quality_flags["source_depth"], "0,5");
        assert_eq!(quality_flags["source_status"], "1");
        assert_eq!(
            quality_flags["rain_during_sampling_codes"],
            serde_json::json!(["0"])
        );

        let status_variants: (Option<String>, String) = connection
            .query_row(
                "SELECT json_extract(o.quality_flags,'$.source_status'),o.quality_flags
                 FROM temp.staged_observation o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_qualagua_mercurio'
                   AND o.observed_at='1993-10-28T14:01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status_variants.0, None);
        let status_flags: serde_json::Value = serde_json::from_str(&status_variants.1).unwrap();
        assert_eq!(
            status_flags["source_status_variants"],
            serde_json::json!([
                {"code":"", "label":null},
                {"code":"1", "label":"Real"}
            ])
        );

        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn quality_units_match_the_verified_dictionary_and_leave_new_fields_unverified() {
        assert_eq!(water_quality_unit("Salmonelas"), "NMP/100 mL");
        assert_eq!(water_quality_unit("Colifagos"), "NMP/100 mL");
        assert_eq!(water_quality_unit("Detergentes"), "mg/L as LAS");
        assert_eq!(water_quality_unit("AlcalinidadeTotal"), "mg/L as CaCO3");
        assert_eq!(water_quality_unit("SolSedimentaveis"), "mg/L");
        assert_eq!(
            water_quality_unit("FitoplanctonQuantitativo"),
            "unit_unverified"
        );
        assert_eq!(
            water_quality_unit("CondutividadeEspecifica"),
            "unit_unverified"
        );
    }

    #[test]
    fn quality_record_key_normalizes_only_numeric_depth_and_rejects_invalid_depth() {
        let columns = HashMap::from([
            ("NumMedicao".to_owned(), 0),
            ("PosHorizColeta".to_owned(), 1),
            ("PosVertColeta".to_owned(), 2),
            ("Profundidade".to_owned(), 3),
        ]);
        let key = |depth: &str| {
            water_quality_record_key(&StringRecord::from(vec!["2", "6", "2", depth]), &columns)
        };
        assert_eq!(key("0,5").unwrap(), key("0,50").unwrap());
        assert_eq!(key("0,5").unwrap(), key("0.500").unwrap());
        assert_ne!(key("0,5").unwrap(), key("0,6").unwrap());
        let normalized: serde_json::Value = serde_json::from_str(&key("0,50").unwrap()).unwrap();
        assert_eq!(normalized["depth"], "0.5");
        let missing: serde_json::Value = serde_json::from_str(&key("").unwrap()).unwrap();
        assert_eq!(missing["depth"], "");
        for invalid in ["deep", "NaN", "inf", "-inf"] {
            assert!(key(invalid).is_err(), "accepted invalid depth {invalid:?}");
        }
    }

    #[test]
    fn event_timestamps_accept_only_the_verified_hour_forms() {
        let source_date = "20/08/2024";
        for hour in ["15:00", "01/01/1900 15:00"] {
            let (date, observed_at, source_time) =
                parse_event_timestamp(source_date, hour).unwrap();
            assert_eq!(date, NaiveDate::from_ymd_opt(2024, 8, 20).unwrap());
            assert_eq!(observed_at, "2024-08-20T15:00");
            assert_eq!(source_time, format!("{source_date}; {hour}"));
        }
        for hour in [
            "unverified 15:00",
            "UTC 15:00",
            "20/08/2024 15:00",
            "01/01/1900 15:00 UTC",
            "1:00",
        ] {
            assert!(
                parse_event_timestamp(source_date, hour).is_err(),
                "accepted unverified hour form {hour:?}"
            );
        }
    }

    #[test]
    fn same_timestamp_measurements_survive_latest_revision_and_repeat_imports() {
        let (mut connection, database_path, first_request) = test_db();
        let date = NaiveDate::from_ymd_opt(2018, 2, 23).unwrap();
        let date_text = date.format("%Y-%m-%d").to_string();
        let filter = HashSet::from(["ana_resumodescarga_vazao".to_owned()]);
        let source = include_bytes!("../tests/fixtures/ana-74100000-resumodescarga.csv");
        let summary = source
            .split_inclusive(|byte| *byte == b'\n')
            .filter(|line| !line.starts_with(b"74100000;1;"))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        let original_archive = write_archive(&[("74100000_ResumoDescarga.csv", &summary)]);
        let original_size = fs::metadata(&original_archive).unwrap().len();
        let original = parse_archive(
            &mut connection,
            &original_archive,
            original_size,
            &first_request,
            "74100000",
            None,
            StartSpec::Date(date),
            date,
            Some(&filter),
        )
        .unwrap();
        assert_eq!(
            original.checked.len(),
            1,
            "unexpected ANA checked coverage: {:?}",
            original.checked
        );
        let first_staged: i64 = connection
            .query_row("SELECT count(*) FROM temp.staged_observation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(first_staged, 2);
        let first_manifest = db::create_provider_manifest(
            &connection,
            &first_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "74100000",
            &date_text,
            &date_text,
            original_archive.to_str().unwrap(),
        )
        .unwrap();
        let first = apply_parsed_archive(&mut connection, &first_request, first_manifest, original)
            .unwrap();
        assert_eq!((first.inserted, first.updated), (2, 0));
        let second_request = db::request_id();
        db::create_request(
            &connection,
            &second_request,
            PROVIDER,
            STATION_TYPE,
            "[\"74100000\"]",
            "[\"ana_resumodescarga_vazao\"]",
            "incremental",
            "latest",
            &date_text,
        )
        .unwrap();
        let mut revised_source = summary.clone();
        let old_value = b"\"1630,0\"";
        let offset = revised_source
            .windows(old_value.len())
            .position(|window| window == old_value)
            .unwrap();
        revised_source[offset..offset + old_value.len()].copy_from_slice(b"\"1630,1\"");
        let revised_archive = write_archive(&[("74100000_ResumoDescarga.csv", &revised_source)]);
        let revised_size = fs::metadata(&revised_archive).unwrap().len();
        let revised = parse_archive(
            &mut connection,
            &revised_archive,
            revised_size,
            &second_request,
            "74100000",
            None,
            StartSpec::Latest,
            date,
            Some(&filter),
        )
        .unwrap();
        assert_eq!(revised.resolved_starts.values().next().unwrap(), &date_text);
        let second_manifest = db::create_provider_manifest(
            &connection,
            &second_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "74100000",
            &date_text,
            &date_text,
            revised_archive.to_str().unwrap(),
        )
        .unwrap();
        let second =
            apply_parsed_archive(&mut connection, &second_request, second_manifest, revised)
                .unwrap();
        assert_eq!((second.inserted, second.updated), (0, 2));

        let same_time: Vec<(String, Option<f64>, String)> = connection
            .prepare(
                "SELECT o.source_record_key,o.value,o.import_request_id
                 FROM observed_value o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_resumodescarga_vazao'
                   AND s.consistency='2' AND o.observed_at='2018-02-23T10:53'
                 ORDER BY o.source_record_key",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            same_time,
            [
                (
                    "measurement=233".to_owned(),
                    Some(1630.1),
                    second_request.clone()
                ),
                (
                    "measurement=234".to_owned(),
                    Some(1780.0),
                    second_request.clone()
                ),
            ]
        );

        db::clear_staging(&connection).unwrap();
        let repeated = parse_archive(
            &mut connection,
            &revised_archive,
            revised_size,
            &second_request,
            "74100000",
            None,
            StartSpec::Latest,
            date,
            Some(&filter),
        )
        .unwrap();
        let repeat_manifest = db::create_provider_manifest(
            &connection,
            &second_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "74100000-repeat",
            &date_text,
            &date_text,
            revised_archive.to_str().unwrap(),
        )
        .unwrap();
        let repeat =
            apply_parsed_archive(&mut connection, &second_request, repeat_manifest, repeated)
                .unwrap();
        assert_eq!((repeat.inserted, repeat.updated), (0, 2));
        let observations: i64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(observations, 2);

        drop(connection);
        let _ = fs::remove_file(original_archive);
        let _ = fs::remove_file(revised_archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn equivalent_quality_depth_formats_revise_the_same_147_sample_cells() {
        let (mut connection, database_path, first_request) = test_db();
        let source = include_bytes!("../tests/fixtures/ana-74100000-qualagua.csv");
        let mut one_sample = Vec::new();
        let mut saw_header = false;
        for line in source.split_inclusive(|byte| *byte == b'\n') {
            one_sample.extend_from_slice(line);
            if !saw_header && line.starts_with(b"EstacaoCodigo;") {
                saw_header = true;
            } else if saw_header && line.starts_with(b"74100000;") {
                break;
            }
        }
        assert!(saw_header);
        let marker = b";0,5;";
        let offset = one_sample
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap();
        assert_eq!(
            one_sample
                .windows(marker.len())
                .filter(|window| *window == marker)
                .count(),
            1
        );
        let first_archive = write_archive(&[("74100000_QualAgua.csv", &one_sample)]);
        let first_size = fs::metadata(&first_archive).unwrap().len();
        let date = NaiveDate::from_ymd_opt(2024, 8, 20).unwrap();
        let date_text = date.format("%Y-%m-%d").to_string();
        let first = parse_archive(
            &mut connection,
            &first_archive,
            first_size,
            &first_request,
            "74100000",
            None,
            StartSpec::Date(date),
            date,
            None,
        )
        .unwrap();
        assert_eq!(first.counts.parsed_rows, 1);
        let first_manifest = db::create_provider_manifest(
            &connection,
            &first_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "qa-depth-original",
            &date_text,
            &date_text,
            first_archive.to_str().unwrap(),
        )
        .unwrap();
        let first_counts =
            apply_parsed_archive(&mut connection, &first_request, first_manifest, first).unwrap();
        assert_eq!((first_counts.inserted, first_counts.updated), (147, 0));

        let second_request = db::request_id();
        db::create_request(
            &connection,
            &second_request,
            PROVIDER,
            STATION_TYPE,
            "[\"74100000\"]",
            "[\"all\"]",
            "incremental",
            "latest",
            &date_text,
        )
        .unwrap();
        db::clear_staging(&connection).unwrap();
        let mut revised_source = one_sample.clone();
        revised_source.splice(offset..offset + marker.len(), b";0,50;".iter().copied());
        let revised_archive = write_archive(&[("74100000_QualAgua.csv", &revised_source)]);
        let revised_size = fs::metadata(&revised_archive).unwrap().len();
        let revised = parse_archive(
            &mut connection,
            &revised_archive,
            revised_size,
            &second_request,
            "74100000",
            None,
            StartSpec::Latest,
            date,
            None,
        )
        .unwrap();
        let revised_manifest = db::create_provider_manifest(
            &connection,
            &second_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "qa-depth-canonical",
            &date_text,
            &date_text,
            revised_archive.to_str().unwrap(),
        )
        .unwrap();
        let revised_counts =
            apply_parsed_archive(&mut connection, &second_request, revised_manifest, revised)
                .unwrap();
        assert_eq!((revised_counts.inserted, revised_counts.updated), (0, 147));
        let observation_count: i64 = connection
            .query_row("SELECT count(*) FROM observed_value", [], |row| row.get(0))
            .unwrap();
        assert_eq!(observation_count, 147);
        let (record_key, flags): (String, String) = connection
            .query_row(
                "SELECT o.source_record_key,o.quality_flags
                 FROM observed_value o JOIN series s ON s.series_id=o.series_id
                 WHERE s.variable_code='ana_qualagua_ph'
                   AND o.observed_at='2024-08-20T15:00'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let record_key: serde_json::Value = serde_json::from_str(&record_key).unwrap();
        assert_eq!(record_key["depth"], "0.5");
        let flags: serde_json::Value = serde_json::from_str(&flags).unwrap();
        assert_eq!(flags["source_depth"], "0,50");

        drop(connection);
        let _ = fs::remove_file(first_archive);
        let _ = fs::remove_file(revised_archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn annual_mean_month_reporting_context_refreshes_at_latest_boundary() {
        let (mut connection, database_path, request_id) = test_db();
        let cotas = include_bytes!("../tests/fixtures/ana-74100000-cotas.csv");
        let archive = write_archive(&[("74100000_Cotas.csv", cotas)]);
        let code = "ana_stage_type1_md1_hnone_annual_mean_reported";
        let filter = HashSet::from([code.to_owned()]);
        let archive_size = fs::metadata(&archive).unwrap().len();
        parse_archive(
            &mut connection,
            &archive,
            archive_size,
            &request_id,
            "74100000",
            None,
            StartSpec::Date(NaiveDate::from_ymd_opt(1965, 1, 1).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
            Some(&filter),
        )
        .unwrap();
        let series_id: i64 = connection
            .query_row(
                "SELECT series_id FROM series WHERE variable_code=?1 AND consistency='1'",
                [code],
                |row| row.get(0),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sync_state(series_id,last_successful_start,last_successful_end,request_id)
                 VALUES (?1,'1965-01-01','1965-12-01',?2)",
                rusqlite::params![series_id, request_id],
            )
            .unwrap();
        db::clear_staging(&connection).unwrap();
        parse_archive(
            &mut connection,
            &archive,
            archive_size,
            &request_id,
            "74100000",
            None,
            StartSpec::Latest,
            NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
            Some(&filter),
        )
        .unwrap();
        let refresh: (String, Option<f64>) = connection
            .query_row(
                "SELECT observed_at,value FROM temp.staged_observation
                 WHERE series_id=?1 AND observed_at='1965-12-01'",
                [series_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(refresh, ("1965-12-01".to_owned(), Some(244.0)));
        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn reports_excluded_products_and_rejects_unknown_archive_files() {
        let (mut connection, database_path, request_id) = test_db();
        let known = write_archive(&[("737039_CurvaDescarga.csv", b"excluded product")]);
        let unsupported_error = stage_archive(
            &mut connection,
            &request_id,
            &known,
            NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2000, 1, 31).unwrap(),
        )
        .err()
        .unwrap();
        assert!(
            unsupported_error
                .to_string()
                .contains("no supported observation products")
        );

        let rain = include_bytes!("../tests/fixtures/ana-737039-chuvas.csv");
        let mixed = write_archive(&[
            ("737039_Chuvas.csv", rain),
            ("737039_CurvaDescarga.csv", b"excluded product"),
        ]);
        let summary = stage_archive(
            &mut connection,
            &request_id,
            &mixed,
            NaiveDate::from_ymd_opt(1984, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(1984, 12, 31).unwrap(),
        )
        .unwrap();
        assert!(summary.warnings.iter().any(|warning| {
            warning.contains("737039_CurvaDescarga.csv")
                && warning.contains("excluded from observation-series parsing")
        }));

        let directory_only = fresh_path("zip");
        let mut directory = ZipWriter::new(File::create(&directory_only).unwrap());
        directory
            .add_directory("737039_folder/", SimpleFileOptions::default())
            .unwrap();
        directory.finish().unwrap();
        let directory_error = stage_archive(
            &mut connection,
            &request_id,
            &directory_only,
            NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2000, 1, 31).unwrap(),
        )
        .err()
        .unwrap();
        assert!(
            directory_error
                .to_string()
                .contains("no supported observation products")
        );

        let unknown = write_archive(&[("737039_NewMeasurement.csv", b"unknown")]);
        assert!(
            stage_archive(
                &mut connection,
                &request_id,
                &unknown,
                NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(2000, 1, 31).unwrap(),
            )
            .is_err()
        );
        drop(connection);
        let _ = fs::remove_file(known);
        let _ = fs::remove_file(mixed);
        let _ = fs::remove_file(directory_only);
        let _ = fs::remove_file(unknown);
        remove_test_db(&database_path);
    }

    #[test]
    fn validates_supported_level_flow_variable_shapes_before_network_access() {
        validate_variable_filter(&HashSet::from([
            "ana_stage_type1_md1_hnone_annual_mean_reported".to_owned(),
            "ana_discharge_method4_md0_h0700_monthly_mean".to_owned(),
            "ana_resumodescarga_vazao".to_owned(),
            "ana_sedimentos_temperaturadaagua".to_owned(),
            "ana_qualagua_condutividadeespecifica".to_owned(),
            "ana_rain_type1_annual_total_reported".to_owned(),
        ]))
        .unwrap();
        assert!(
            validate_variable_filter(&HashSet::from([
                "ana_stage_type7_md1_hnone_daily".to_owned()
            ]))
            .is_err()
        );
        assert!(
            validate_variable_filter(&HashSet::from(["ana_qualagua_unknown".to_owned()])).is_err()
        );
    }

    #[test]
    fn paginates_catalog_with_verified_headers_and_preserves_station_metadata() {
        let (connection, database_path, request_id) = test_db();
        let first_page = (1..=100)
            .map(|station| {
                if station == 1 {
                    serde_json::json!({
                        "id": "00000001",
                        "nome": "Test station",
                        "nomeMunicipio": "Test municipality",
                        "nomeEstado": "Rio Grande do Sul",
                        "latitude": "-30.25",
                        "longitude": -51.5,
                        "altitude": 12.0
                    })
                } else {
                    serde_json::json!({"id": format!("{station:08}")})
                }
            })
            .collect::<Vec<_>>();
        let pages = [
            serde_json::json!({
                "content": first_page,
                "number": 0,
                "size": 100,
                "numberOfElements": 100,
                "totalElements": 101,
                "totalPages": 2,
                "last": false
            }),
            serde_json::json!({
                "content": [{"id": 48000}],
                "number": 1,
                "size": 100,
                "numberOfElements": 1,
                "totalElements": 101,
                "totalPages": 2,
                "last": true
            }),
        ]
        .map(|page| serde_json::to_vec(&page).unwrap())
        .to_vec();
        let (api, server) = mock_catalog_server(pages);
        let client = portal_client().unwrap();
        let portal = PortalConfig {
            signing_key: b"test-only-mock-key".to_vec(),
            issuer: "local-test".to_owned(),
            permissions: vec!["read".to_owned()],
        };
        let mut limiter = RequestRateLimiter::default();
        let stations = catalog_stations(
            &connection,
            &client,
            &portal,
            &request_id,
            &mut limiter,
            &api,
        )
        .unwrap();
        let headers = server.join().unwrap();
        assert_eq!(stations.len(), 101);
        assert_eq!(stations[0].code, "00000001");
        assert_eq!(stations[0].name.as_deref(), Some("Test station"));
        assert_eq!(stations[0].region.as_deref(), Some("Test municipality"));
        assert_eq!(stations[0].uf.as_deref(), Some("RS"));
        assert_eq!(stations[0].latitude, Some(-30.25));
        assert_eq!(stations[0].longitude, Some(-51.5));
        assert_eq!(stations[0].elevation_m, Some(12.0));
        assert_eq!(stations[100].code, "48000");
        let station_id = db::store_station_for(
            &connection,
            PROVIDER,
            STATION_TYPE,
            "hidroweb-conventional-csv",
            &stations[0],
        )
        .unwrap();
        let stored = connection
            .query_row(
                "SELECT name, region, uf, latitude, longitude FROM station WHERE station_id=?1",
                [station_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<f64>>(3)?,
                        row.get::<_, Option<f64>>(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(stored.0.as_deref(), Some("Test station"));
        assert_eq!(stored.1.as_deref(), Some("Test municipality"));
        assert_eq!(stored.2.as_deref(), Some("RS"));
        assert_eq!(stored.3, Some(-30.25));
        assert_eq!(stored.4, Some(-51.5));
        assert_eq!(headers.len(), 2);
        for names in headers {
            assert!(names.contains(&"authorization".to_owned()));
            assert!(names.contains(&"hidroweb-front".to_owned()));
            assert!(names.contains(&"content-type".to_owned()));
            assert!(!names.contains(&"token".to_owned()));
        }
        let attempts: u64 = connection
            .query_row(
                "SELECT count(*) FROM http_attempt WHERE request_id=?1 AND status_code=200",
                [&request_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 2);
        drop(connection);
        remove_test_db(&database_path);
    }

    #[test]
    fn expands_leap_day_and_keeps_consistency_and_measurement_type_as_identity() {
        let (mut connection, database_path, request_id) = test_db();
        let csv = rain_csv(&[
            ("01/02/2020".to_owned(), "1".to_owned(), 1, 29, 2.5),
            ("01/02/2020".to_owned(), "2".to_owned(), 1, 29, 3.5),
            ("01/02/2020".to_owned(), "1".to_owned(), 2, 29, 4.5),
        ]);
        let archive = write_archive(&[("737039_Chuvas.csv", &csv)]);
        stage_archive(
            &mut connection,
            &request_id,
            &archive,
            NaiveDate::from_ymd_opt(2020, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2020, 2, 29).unwrap(),
        )
        .unwrap();
        let rows: u64 = connection.query_row(
            "SELECT count(*) FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
             WHERE r.variable_code LIKE 'ana_rain_type%_daily' AND s.observed_at='2020-02-29'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(rows, 3);
        let identities: u64 = connection
            .query_row(
                "SELECT count(DISTINCT r.series_id) FROM temp.staged_observation s
             JOIN series r ON r.series_id=s.series_id
             WHERE r.variable_code LIKE 'ana_rain_type%_daily' AND s.observed_at='2020-02-29'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(identities, 3);
        let values: Vec<f64> = connection
            .prepare(
                "SELECT s.value FROM temp.staged_observation s JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code LIKE 'ana_rain_type%_daily' AND s.observed_at='2020-02-29'
                 ORDER BY s.value",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(values, vec![2.5, 3.5, 4.5]);
        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn counts_nonleap_day_omissions_and_maps_annual_rainfall_total() {
        let (mut connection, database_path, request_id) = test_db();
        let invalid_day = rain_csv(&[("01/02/2021".to_owned(), "1".to_owned(), 1, 29, 2.5)]);
        let archive = write_archive(&[("737039_Chuvas.csv", &invalid_day)]);
        let summary = stage_archive(
            &mut connection,
            &request_id,
            &archive,
            NaiveDate::from_ymd_opt(2021, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2021, 2, 28).unwrap(),
        )
        .unwrap();
        assert_eq!(summary.counts.rejected, 1);
        assert!(summary.warnings.iter().any(|warning| {
            warning.contains("1 nonempty daily fields") && warning.contains(RAIN_PRODUCT)
        }));
        let invalid_day_staged: u64 = connection
            .query_row(
                "SELECT count(*) FROM temp.staged_observation WHERE source_time LIKE '%day 29'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(invalid_day_staged, 0);
        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);

        let (mut connection, database_path, request_id) = test_db();
        let source = decode_csv(include_bytes!("../tests/fixtures/ana-737039-chuvas.csv")).unwrap();
        let (offset, _) = parse_preamble(&source, CsvKind::Rain).unwrap();
        let mut reader = ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .from_reader(&source.as_bytes()[offset..]);
        let headers = reader.headers().unwrap().clone();
        let columns = index_headers(&headers).unwrap();
        let mut writer = WriterBuilder::new().delimiter(b';').from_writer(Vec::new());
        writer.write_record(&headers).unwrap();
        for (index, row) in reader.records().enumerate() {
            let mut fields = row.unwrap().iter().map(str::to_owned).collect::<Vec<_>>();
            if index == 0 {
                fields[columns["TotalAnual"]] = "12,5".to_owned();
                fields[columns["TotalAnualStatus"]] = "1".to_owned();
            }
            writer.write_record(fields).unwrap();
        }
        let mut annual_source = source.as_bytes()[..offset].to_vec();
        annual_source.extend_from_slice(&writer.into_inner().unwrap());
        let archive = write_archive(&[("737039_Chuvas.csv", &annual_source)]);
        let summary = stage_archive(
            &mut connection,
            &request_id,
            &archive,
            NaiveDate::from_ymd_opt(1900, 1, 1).unwrap(),
            Utc::now().date_naive(),
        )
        .unwrap();
        assert!(
            summary
                .variables
                .contains("ana_rain_type1_annual_total_reported")
        );
        let (value, flags): (Option<f64>, String) = connection
            .query_row(
                "SELECT s.value, s.quality_flags FROM temp.staged_observation s
                 JOIN series r ON r.series_id=s.series_id
                 WHERE r.variable_code='ana_rain_type1_annual_total_reported'
                   AND s.observed_at='1984-05-01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(value, Some(12.5));
        assert!(flags.contains("\"aggregation_year\":1984"));
        assert!(flags.contains("\"source_reporting_month\":\"1984-05\""));
        drop(connection);
        let _ = fs::remove_file(archive);
        remove_test_db(&database_path);
    }

    #[test]
    fn reports_no_coverage_staleness_and_incremental_ranges_over_sixty_days() {
        let mut summary = ParseSummary::default();
        summary.streams.insert(
            "737039/ana_climate_p11_h0700_daily consistency=1".to_owned(),
            StreamCoverage {
                requested_rows: 0,
                available_through: Some("1984-12-31".to_owned()),
            },
        );
        let end = NaiveDate::from_ymd_opt(2020, 12, 31).unwrap();
        let historical = station_warnings(
            "737039",
            "historical",
            StartSpec::Date(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
            end,
            &summary,
        );
        assert!(
            historical
                .iter()
                .any(|warning| warning.contains("no source rows overlapped"))
        );
        assert!(
            historical
                .iter()
                .any(|warning| warning.contains("archive coverage ends before requested end"))
        );

        let sixty_start = end - chrono::Duration::days(60);
        let sixty = station_warnings(
            "737039",
            "incremental",
            StartSpec::Date(sixty_start),
            end,
            &summary,
        );
        assert!(
            !sixty
                .iter()
                .any(|warning| warning.contains("incremental request spans"))
        );

        let sixty_one_start = end - chrono::Duration::days(61);
        let sixty_one = station_warnings(
            "737039",
            "incremental",
            StartSpec::Date(sixty_one_start),
            end,
            &summary,
        );
        assert!(
            sixty_one
                .iter()
                .any(|warning| warning.contains("incremental request spans"))
        );
    }

    #[test]
    fn retries_a_truncated_public_get_and_ledgers_partial_bytes() {
        let (connection, database_path, request_id) = test_db();
        let (url, server) = mock_server(vec![(5, b"ab".to_vec()), (2, b"ok".to_vec())]);
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut limiter = RequestRateLimiter::default();
        let body = fetch_public_text(
            &connection,
            &client,
            &request_id,
            &mut limiter,
            &url,
            32,
            "test public GET",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(body, b"ok");
        let attempts: Vec<(i64, Option<i64>, Option<String>, i64)> = connection
            .prepare(
                "SELECT attempt_number, status_code, error, response_bytes FROM http_attempt
                 WHERE request_id=?1 ORDER BY attempt_number",
            )
            .unwrap()
            .query_map([&request_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].0, 1);
        assert_eq!(attempts[0].1, Some(200));
        assert!(matches!(
            attempts[0].2.as_deref(),
            Some("response body read failed")
                | Some("response ended before its declared content length")
        ));
        assert_eq!(attempts[0].3, 2);
        assert_eq!(attempts[1], (2, Some(200), None, 2));
        drop(connection);
        remove_test_db(&database_path);
    }

    #[test]
    fn rejects_declared_oversize_public_get_without_retrying() {
        let (connection, database_path, request_id) = test_db();
        let (url, server) = mock_server(vec![(100, b"".to_vec())]);
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut limiter = RequestRateLimiter::default();
        let error = fetch_public_text(
            &connection,
            &client,
            &request_id,
            &mut limiter,
            &url,
            32,
            "test public GET",
        )
        .err()
        .unwrap();
        server.join().unwrap();
        assert!(error.to_string().contains("size limit"));
        let attempt_count: i64 = connection
            .query_row(
                "SELECT count(*) FROM http_attempt WHERE request_id=?1",
                [&request_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attempt_count, 1);
        drop(connection);
        remove_test_db(&database_path);
    }

    #[test]
    fn honors_retry_after_values_without_shortening_them() {
        assert_eq!(parse_retry_after("31"), Some(Duration::from_secs(31)));
        assert_eq!(parse_retry_after("300"), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("301"), Some(Duration::from_secs(301)));
        assert!(parse_retry_after("not-a-delay").is_none());
    }

    #[test]
    fn removes_only_owned_archives_reconciled_from_interrupted_ana_requests() {
        let (connection, database_path, abandoned_request) = test_db();
        let downloads_dir = fresh_path("downloads");
        fs::create_dir_all(&downloads_dir).unwrap();
        let archive = downloads_dir.join(format!("ana-{abandoned_request}-737039.zip"));
        let partial = PathBuf::from(format!("{}.part", archive.display()));
        fs::write(&archive, b"abandoned archive").unwrap();
        fs::write(&partial, b"partial archive").unwrap();

        let external_dir = fresh_path("outside");
        fs::create_dir_all(&external_dir).unwrap();
        let external_archive = external_dir.join(format!("ana-{abandoned_request}-737039.zip"));
        fs::write(&external_archive, b"keep outside files").unwrap();
        db::create_provider_manifest(
            &connection,
            &abandoned_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "737039",
            "1984-01-01",
            "1984-12-31",
            &archive.to_string_lossy(),
        )
        .unwrap();
        db::create_provider_manifest(
            &connection,
            &abandoned_request,
            PROVIDER,
            ARCHIVE_PRODUCT,
            "737039-external",
            "1984-01-01",
            "1984-12-31",
            &external_archive.to_string_lossy(),
        )
        .unwrap();
        db::reconcile_abandoned(&connection).unwrap();

        let next_request = db::request_id();
        db::create_request(
            &connection,
            &next_request,
            PROVIDER,
            STATION_TYPE,
            "[]",
            "[]",
            "historical",
            "1984-01-01",
            "1984-12-31",
        )
        .unwrap();
        let mut warnings = Vec::new();
        cleanup_failed_downloads(&connection, &next_request, &downloads_dir, &mut warnings)
            .unwrap();
        assert!(warnings.is_empty());
        assert!(!archive.exists());
        assert!(!partial.exists());
        assert!(external_archive.exists());

        drop(connection);
        let _ = fs::remove_file(external_archive);
        let _ = fs::remove_dir(external_dir);
        let _ = fs::remove_dir(downloads_dir);
        remove_test_db(&database_path);
    }

    #[test]
    fn rejects_short_rows_and_names_missing_or_unverified_columns() {
        let (mut connection, database_path, request_id) = test_db();
        let source = decode_csv(include_bytes!("../tests/fixtures/ana-737039-chuvas.csv")).unwrap();
        let (offset, _) = parse_preamble(&source, CsvKind::Rain).unwrap();
        let mut reader = ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .from_reader(&source.as_bytes()[offset..]);
        let headers = reader.headers().unwrap().clone();
        let base = reader.records().next().unwrap().unwrap();
        let preamble = source[..offset].to_owned();
        let mut columns = index_headers(&headers).unwrap();
        columns.remove("TotalAnual");
        let missing_header = validate_headers(&columns, CsvKind::Rain).unwrap_err();
        assert!(missing_header.to_string().contains("TotalAnual"));

        let mut short_writer = WriterBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .from_writer(Vec::new());
        short_writer.write_record(&headers).unwrap();
        short_writer
            .write_record(base.iter().take(base.len() - 1))
            .unwrap();
        let mut short_csv = preamble.as_bytes().to_vec();
        short_csv.extend_from_slice(&short_writer.into_inner().unwrap());
        let short_archive = write_archive(&[("737039_Chuvas.csv", &short_csv)]);
        let error = stage_archive(
            &mut connection,
            &request_id,
            &short_archive,
            NaiveDate::from_ymd_opt(1984, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(1984, 12, 31).unwrap(),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("fewer fields than its header"));

        let mut extra_headers = headers.iter().map(str::to_owned).collect::<Vec<_>>();
        extra_headers.push("UnverifiedColumn".to_owned());
        let mut extra_fields = base.iter().map(str::to_owned).collect::<Vec<_>>();
        extra_fields.push("unexpected".to_owned());
        let mut extra_writer = WriterBuilder::new().delimiter(b';').from_writer(Vec::new());
        extra_writer.write_record(&extra_headers).unwrap();
        extra_writer.write_record(&extra_fields).unwrap();
        let mut extra_csv = preamble.into_bytes();
        extra_csv.extend_from_slice(&extra_writer.into_inner().unwrap());
        let extra_archive = write_archive(&[("737039_Chuvas.csv", &extra_csv)]);
        let error = stage_archive(
            &mut connection,
            &request_id,
            &extra_archive,
            NaiveDate::from_ymd_opt(1984, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(1984, 12, 31).unwrap(),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("UnverifiedColumn"));

        drop(connection);
        let _ = fs::remove_file(short_archive);
        let _ = fs::remove_file(extra_archive);
        remove_test_db(&database_path);
    }
}

//! Transient provider intake. A successful sink call transfers one independent
//! native source; this module creates no collection or persistent provenance.
use super::common::http;
use super::{Batch, DateRange, Request, Source, providers};
use anyhow::Result;
use chrono::{DateTime, Duration as TimeDelta, Utc};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Data,
    Catalog,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInterval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}
#[derive(Clone, Debug)]
pub struct SourceReceipt {
    pub source: Source,
    /// Provider identity or caller-supplied import identity, never credentials.
    pub identity: String,
    pub kind: SourceKind,
    pub sha256: String,
    pub byte_length: u64,
    pub request_range: DateRange,
    pub request_bbox: Option<[f64; 4]>,
    pub cycle: Option<DateTime<Utc>>,
    pub lead_hours: Option<i64>,
    pub intervals: Vec<SourceInterval>,
}
#[derive(Clone, Debug)]
pub struct InvalidMeasurement {
    pub station: String,
    pub variable: String,
    pub at: DateTime<chrono::FixedOffset>,
}
#[derive(Clone, Debug)]
pub struct NativeSource {
    pub receipt: SourceReceipt,
    pub batches: Vec<Batch>,
    /// Supporting request bytes (for example an ECMWF field index).
    pub supporting_receipts: Vec<SourceReceipt>,
    /// Keep these guards until canonical publication succeeds or the unit aborts.
    pub source_artifacts: Vec<SourceArtifact>,
    pub invalid_measurements: Vec<InvalidMeasurement>,
}
/// An owned transient source payload. It exposes no pathname and creates no
/// persistent provenance. Clones keep the same private file/directory alive.
#[derive(Clone)]
pub struct SourceArtifact {
    _storage: std::sync::Arc<ArtifactStorage>,
}
enum ArtifactStorage {
    File { _path: tempfile::TempPath },
    Directory { _directory: tempfile::TempDir },
}
impl std::fmt::Debug for SourceArtifact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceArtifact { retained: true }")
    }
}
impl SourceArtifact {
    pub(crate) fn from_bytes(
        bytes: &[u8],
        scratch: &Path,
        options: &NativeOptions<'_>,
    ) -> std::result::Result<Self, StreamError> {
        let mut file = tempfile::Builder::new()
            .prefix(".native-source-")
            .tempfile_in(scratch)
            .map_err(|e| failure(StreamFailure::Local, e))?;
        for chunk in bytes.chunks(65536) {
            options.check()?;
            file.write_all(chunk)
                .map_err(|e| failure(StreamFailure::Local, e))?;
        }
        Ok(Self::file(file.into_temp_path()))
    }
    fn file(path: tempfile::TempPath) -> Self {
        Self {
            _storage: std::sync::Arc::new(ArtifactStorage::File { _path: path }),
        }
    }
    fn snapshot(directory: tempfile::TempDir) -> Self {
        Self {
            _storage: std::sync::Arc::new(ArtifactStorage::Directory {
                _directory: directory,
            }),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFailure {
    Unavailable,
    Invalid,
    Cancelled,
    Local,
    Sink,
    Authentication,
}
#[derive(Debug)]
pub struct StreamError {
    pub kind: StreamFailure,
    pub message: String,
    /// Number of independent sources the sink accepted before this failure.
    pub completed_sources: usize,
}
impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for StreamError {}
impl From<http::ProviderError> for StreamError {
    fn from(e: http::ProviderError) -> Self {
        Self {
            kind: match e {
                http::ProviderError::Unavailable(_) => StreamFailure::Unavailable,
                http::ProviderError::Authentication(_) => StreamFailure::Authentication,
                http::ProviderError::Invalid(_) => StreamFailure::Invalid,
            },
            message: e.to_string(),
            completed_sources: 0,
        }
    }
}
pub(crate) fn failure(kind: StreamFailure, e: impl std::fmt::Display) -> StreamError {
    StreamError {
        kind,
        message: e.to_string(),
        completed_sources: 0,
    }
}
#[derive(Clone, Debug, Default)]
pub struct StreamReport {
    pub completed_sources: usize,
}

pub struct NativeOptions<'a> {
    pub timeout: Duration,
    pub window_days: u32,
    /// Explicit order. Defaults to the provider's published lead schedule.
    pub forecast_leads: Option<Vec<i64>>,
    pub minimum_delay: Option<Duration>,
    pub cancelled: Option<&'a dyn Fn() -> bool>,
    /// Called immediately before each provider data request.
    pub requesting_lead: Option<&'a dyn Fn(i64, usize, usize)>,
    /// Treat request.source_timezone as a fallback only for unzoned ANA/BNDMET labels.
    pub source_timezone_is_default: bool,
    /// ANA fields that are not finite numbers become explicit missing values.
    pub ana_invalid_measurements_as_missing: bool,
    pub ons_record_policy: providers::ons::hourly::OnsRecordPolicy,
    pub inmet_api_key: Option<&'a str>,
    /// Token without the Bearer prefix.
    pub earthdata_token: Option<&'a str>,
}
impl Default for NativeOptions<'_> {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            window_days: 30,
            forecast_leads: None,
            minimum_delay: None,
            cancelled: None,
            requesting_lead: None,
            source_timezone_is_default: false,
            ana_invalid_measurements_as_missing: false,
            ons_record_policy: Default::default(),
            inmet_api_key: None,
            earthdata_token: None,
        }
    }
}
impl NativeOptions<'_> {
    pub(crate) fn check(&self) -> std::result::Result<(), StreamError> {
        if self.cancelled.is_some_and(|check| check()) {
            Err(failure(StreamFailure::Cancelled, "acquisition cancelled"))
        } else {
            Ok(())
        }
    }
    pub(crate) fn pace(&self, last: Option<Instant>) -> std::result::Result<(), StreamError> {
        self.pace_for(last, Duration::ZERO)
    }
    fn pace_for(
        &self,
        last: Option<Instant>,
        default: Duration,
    ) -> std::result::Result<(), StreamError> {
        let delay = self.minimum_delay.unwrap_or(default);
        if let Some(last) = last {
            while last.elapsed() < delay {
                self.check()?;
                std::thread::sleep(
                    Duration::from_millis(100).min(delay.saturating_sub(last.elapsed())),
                );
            }
        }
        self.check()
    }
}

/// Endpoint injection supports mirrors and local protocol qualification. Native
/// parsing and validation remain identical for every endpoint.
#[derive(Clone, Debug)]
pub struct ProviderEndpoints {
    pub ana: String,
    pub bndmet: String,
    pub ons: String,
    pub ecmwf: String,
    pub noaa: String,
}
impl Default for ProviderEndpoints {
    fn default() -> Self {
        Self {
            ana: providers::ana::telemetry_xml::ANA.into(),
            bndmet: providers::inmet::bndmet::BNDMET.into(),
            ons: providers::ons::hourly::ONS.into(),
            ecmwf: providers::ecmwf::ifs::ENDPOINT.into(),
            noaa: providers::noaa::gfs::ENDPOINT.into(),
        }
    }
}
#[derive(Clone)]
struct HttpClients {
    timeout: Duration,
    client: reqwest::blocking::Client,
    public: reqwest::blocking::Client,
}
pub struct NativeClient {
    endpoints: ProviderEndpoints,
    request_clock: std::sync::Mutex<std::collections::BTreeMap<Source, Instant>>,
    clients: std::sync::Mutex<Option<HttpClients>>,
}
impl Default for NativeClient {
    fn default() -> Self {
        Self::new(ProviderEndpoints::default())
    }
}
impl NativeClient {
    pub fn new(endpoints: ProviderEndpoints) -> Self {
        Self {
            endpoints,
            request_clock: Default::default(),
            clients: Default::default(),
        }
    }
    fn http_clients(&self, timeout: Duration) -> std::result::Result<HttpClients, StreamError> {
        let mut cache = self
            .clients
            .lock()
            .map_err(|_| failure(StreamFailure::Local, "HTTP client lock poisoned"))?;
        if let Some(clients) = cache.as_ref().filter(|clients| clients.timeout == timeout) {
            return Ok(clients.clone());
        }
        let clients = HttpClients {
            timeout,
            client: http::client_with_timeout(Duration::from_secs(10), timeout, false)
                .map_err(|e| failure(StreamFailure::Local, e))?,
            public: http::client_with_timeout(Duration::from_secs(10), timeout, true)
                .map_err(|e| failure(StreamFailure::Local, e))?,
        };
        *cache = Some(clients.clone());
        Ok(clients)
    }
    pub fn fetch(
        &self,
        request: &Request,
        options: &NativeOptions<'_>,
        scratch: &Path,
        mut sink: impl FnMut(NativeSource) -> Result<()>,
    ) -> std::result::Result<StreamReport, StreamError> {
        let mut completed = 0;
        let result = self.visit(request, options, scratch, &mut |source| {
            options.check()?;
            sink(source).map_err(|e| failure(StreamFailure::Sink, e))?;
            completed += 1;
            Ok(())
        });
        result.map_err(|mut e| {
            e.completed_sources = completed;
            e
        })?;
        Ok(StreamReport {
            completed_sources: completed,
        })
    }
    fn visit(
        &self,
        request: &Request,
        options: &NativeOptions<'_>,
        scratch: &Path,
        sink: &mut dyn FnMut(NativeSource) -> std::result::Result<(), StreamError>,
    ) -> std::result::Result<(), StreamError> {
        request
            .validate()
            .map_err(|e| failure(StreamFailure::Invalid, e))?;
        if options.timeout.is_zero() || options.window_days == 0 || options.window_days > 30 {
            return Err(failure(
                StreamFailure::Invalid,
                "timeout must be positive and window_days in 1..=30",
            ));
        }
        options.check()?;
        std::fs::create_dir_all(scratch).map_err(|e| failure(StreamFailure::Local, e))?;
        let clients = self.http_clients(options.timeout)?;
        let route = NativeRoute {
            request,
            options,
            scratch,
            client: &clients.client,
            public: &clients.public,
            endpoints: &self.endpoints,
            clock: &self.request_clock,
            sink,
        };
        match request.source {
            Source::AnaXml => providers::ana::telemetry_xml::visit_native(route),
            Source::Bndmet => providers::inmet::bndmet::visit_native(route),
            Source::Ons => providers::ons::hourly::visit_native(route),
            Source::Ecmwf => providers::ecmwf::ifs::visit_native(route),
            Source::Noaa => providers::noaa::gfs::visit_native(route),
            Source::Imerg => providers::nasa::imerg_early::visit_native(route),
            _ => Err(failure(
                StreamFailure::Invalid,
                "source has no transient intake qualification",
            )),
        }
    }
}
pub(crate) fn header(
    value: Option<&str>,
    env: &str,
    prefix: &str,
) -> std::result::Result<reqwest::header::HeaderValue, StreamError> {
    let value = value
        .map(str::to_owned)
        .or_else(|| std::env::var(env).ok())
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| failure(StreamFailure::Invalid, format!("set {env}")))?;
    let mut header = reqwest::header::HeaderValue::from_str(&format!("{prefix}{}", value.trim()))
        .map_err(|_| failure(StreamFailure::Invalid, format!("invalid {env}")))?;
    header.set_sensitive(true);
    Ok(header)
}
pub(crate) fn with_file(
    bytes: &[u8],
    scratch: &Path,
    options: &NativeOptions<'_>,
    parse: impl FnOnce(&Path) -> Result<Vec<Batch>>,
) -> std::result::Result<(Vec<Batch>, SourceArtifact), StreamError> {
    let mut file =
        tempfile::NamedTempFile::new_in(scratch).map_err(|e| failure(StreamFailure::Local, e))?;
    for chunk in bytes.chunks(65536) {
        options.check()?;
        file.write_all(chunk)
            .map_err(|e| failure(StreamFailure::Local, e))?;
    }
    options.check()?;
    let parsed = parse(file.path());
    options.check()?;
    let batches = parsed.map_err(|e| failure(StreamFailure::Invalid, e))?;
    Ok((batches, SourceArtifact::file(file.into_temp_path())))
}
pub(crate) fn native_source(
    request: &Request,
    range: DateRange,
    identity: String,
    kind: SourceKind,
    bytes: &[u8],
    lead: Option<i64>,
    batches: Vec<Batch>,
) -> std::result::Result<NativeSource, StreamError> {
    native_source_with_digest(
        request,
        range,
        identity,
        kind,
        format!("{:x}", Sha256::digest(bytes)),
        bytes.len() as u64,
        lead,
        batches,
    )
}
#[allow(clippy::too_many_arguments)]
fn native_source_with_digest(
    request: &Request,
    range: DateRange,
    identity: String,
    kind: SourceKind,
    sha256: String,
    byte_length: u64,
    lead: Option<i64>,
    batches: Vec<Batch>,
) -> std::result::Result<NativeSource, StreamError> {
    let mut intervals = vec![];
    let mut cycles = std::collections::BTreeSet::new();
    let mut selected = vec![];
    for batch in batches {
        if !request.selected(&batch) {
            continue;
        }
        let aligned = crate::analysis::align_time(
            &batch.dataset,
            &batch.block,
            &crate::analysis::AlignmentOptions::new(crate::store::Timezone::FixedOffset(0)),
        )
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
        for time in aligned.times {
            if let crate::analysis::AlignedTime::Instant {
                interval: Some(interval),
                ..
            } = time
            {
                let interval = SourceInterval {
                    start: interval.start.to_utc(),
                    end: interval.end.to_utc(),
                };
                if !intervals.contains(&interval) {
                    intervals.push(interval);
                }
            }
        }
        if let Some(cycle) = batch.dataset.attributes.get("cycle") {
            cycles.insert(
                cycle
                    .parse::<DateTime<Utc>>()
                    .map_err(|e| failure(StreamFailure::Invalid, e))?,
            );
        }
        selected.push(batch);
    }
    check_valid(
        cycles.len() <= 1,
        "native source contains different forecast cycles",
    )?;
    let cycle = cycles
        .first()
        .copied()
        .or(request.cycle)
        .filter(|_| matches!(request.source, Source::Ecmwf | Source::Noaa));
    Ok(NativeSource {
        receipt: SourceReceipt {
            source: request.source,
            identity,
            kind,
            sha256,
            byte_length,
            request_range: range,
            request_bbox: request.bbox,
            cycle,
            lead_hours: lead,
            intervals,
        },
        batches: selected,
        supporting_receipts: vec![],
        source_artifacts: vec![],
        invalid_measurements: vec![],
    })
}
/// Import a private, bounded-memory snapshot of the caller's file. The exact
/// original basename is retained for provider parsers that identify products by
/// name. Hashing and parsing use the same owned bytes; the source is untouched.
pub fn import_native(
    request: &Request,
    path: &Path,
    identity: &str,
    scratch: &Path,
    sink: impl FnMut(NativeSource) -> Result<()>,
) -> std::result::Result<StreamReport, StreamError> {
    import_native_with_options(
        request,
        path,
        identity,
        scratch,
        &NativeOptions::default(),
        sink,
    )
}
pub fn import_native_with_options(
    request: &Request,
    path: &Path,
    identity: &str,
    scratch: &Path,
    options: &NativeOptions<'_>,
    mut sink: impl FnMut(NativeSource) -> Result<()>,
) -> std::result::Result<StreamReport, StreamError> {
    request
        .validate()
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
    options.check()?;
    let snapshot = SourceSnapshot::copy(path, scratch, options)?;
    let mut batches = vec![];
    let mut invalid_measurements = vec![];
    let mut emit = |batch| {
        batches.push(batch);
        Ok(())
    };
    let parsed = match request.source {
        Source::AnaXml => providers::ana::telemetry_xml::import_native_file(
            request,
            &snapshot.path,
            options,
            &mut emit,
        ),
        Source::Bndmet => providers::inmet::bndmet::import_native_file(
            request,
            &snapshot.path,
            options,
            &mut emit,
        ),
        Source::Ons => providers::ons::hourly::import_native_file(request, &snapshot.path, options)
            .and_then(|parsed| {
                invalid_measurements = parsed.invalid_measurements;
                for batch in parsed.batches {
                    emit(batch)?;
                }
                Ok(vec![])
            }),
        _ => super::fetch::import_file_batches(request, &snapshot.path, &mut emit),
    };
    options.check()?;
    parsed.map_err(|e| failure(StreamFailure::Invalid, e))?;
    let mut source = native_source_with_digest(
        request,
        request.range,
        identity.into(),
        SourceKind::Data,
        snapshot.sha256,
        snapshot.byte_length,
        None,
        batches,
    )?;
    source
        .source_artifacts
        .push(SourceArtifact::snapshot(snapshot._directory));
    source.invalid_measurements = invalid_measurements;
    options.check()?;
    sink(source).map_err(|e| failure(StreamFailure::Sink, e))?;
    Ok(StreamReport {
        completed_sources: 1,
    })
}
struct SourceSnapshot {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
    sha256: String,
    byte_length: u64,
}
impl SourceSnapshot {
    fn copy(
        source: &Path,
        scratch: &Path,
        options: &NativeOptions<'_>,
    ) -> std::result::Result<Self, StreamError> {
        use std::io::Read;
        let filename = source
            .file_name()
            .ok_or_else(|| failure(StreamFailure::Invalid, "source has no filename"))?;
        std::fs::create_dir_all(scratch).map_err(|e| failure(StreamFailure::Local, e))?;
        let directory = tempfile::Builder::new()
            .prefix(".native-import-")
            .tempdir_in(scratch)
            .map_err(|e| failure(StreamFailure::Local, e))?;
        let path = directory.path().join(filename);
        let mut input =
            std::fs::File::open(source).map_err(|e| failure(StreamFailure::Local, e))?;
        let mut output =
            std::fs::File::create_new(&path).map_err(|e| failure(StreamFailure::Local, e))?;
        let mut digest = Sha256::new();
        let mut length = 0u64;
        let mut buffer = [0u8; 65536];
        loop {
            options.check()?;
            let n = input
                .read(&mut buffer)
                .map_err(|e| failure(StreamFailure::Local, e))?;
            if n == 0 {
                break;
            }
            output
                .write_all(&buffer[..n])
                .map_err(|e| failure(StreamFailure::Local, e))?;
            digest.update(&buffer[..n]);
            length = length
                .checked_add(n as u64)
                .ok_or_else(|| failure(StreamFailure::Local, "source byte length overflow"))?;
        }
        output
            .flush()
            .map_err(|e| failure(StreamFailure::Local, e))?;
        Ok(Self {
            _directory: directory,
            path,
            sha256: format!("{:x}", digest.finalize()),
            byte_length: length,
        })
    }
}

pub(crate) struct NativeRoute<'a, 'b> {
    pub request: &'a Request,
    pub options: &'a NativeOptions<'b>,
    pub scratch: &'a Path,
    pub client: &'a reqwest::blocking::Client,
    pub public: &'a reqwest::blocking::Client,
    pub endpoints: &'a ProviderEndpoints,
    pub clock: &'a std::sync::Mutex<std::collections::BTreeMap<Source, Instant>>,
    pub sink: &'a mut dyn FnMut(NativeSource) -> std::result::Result<(), StreamError>,
}
/// Preserve the collection API while sharing the native request path.
pub(crate) fn collect_fetch(
    request: &Request,
    scratch: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
    timeout: Duration,
) -> Result<Vec<String>> {
    NativeClient::default().fetch(
        request,
        &NativeOptions {
            timeout,
            ..Default::default()
        },
        scratch,
        |source| {
            for batch in source.batches {
                emit(batch)?;
            }
            Ok(())
        },
    )?;
    Ok(vec![])
}
pub(crate) struct DownloadedSource {
    pub bytes: Vec<u8>,
    pub supporting_receipts: Vec<SourceReceipt>,
    pub source_artifacts: Vec<SourceArtifact>,
}
/// Common mechanics only: the provider supplies its lead schedule, transport
/// and parser. No provider semantics are selected here.
pub(crate) fn forecast_native(
    route: NativeRoute<'_, '_>,
    default_leads: Vec<i64>,
    download: impl Fn(
        &reqwest::blocking::Client,
        DateTime<Utc>,
        i64,
        [f64; 4],
    ) -> std::result::Result<DownloadedSource, StreamError>,
    parse: impl Fn(&Path, [f64; 4]) -> Result<Vec<Batch>>,
    default_delay: Duration,
) -> std::result::Result<(), StreamError> {
    let NativeRoute {
        request,
        options,
        scratch,
        public,
        sink,
        clock,
        ..
    } = route;
    let cycle = request
        .cycle
        .ok_or_else(|| failure(StreamFailure::Invalid, "forecast requires cycle"))?;
    let bbox = request
        .bbox
        .ok_or_else(|| failure(StreamFailure::Invalid, "forecast requires bbox"))?;
    let leads = options.forecast_leads.clone().unwrap_or(default_leads);
    check_valid(
        !leads.is_empty()
            && leads
                .iter()
                .all(|n| *n >= 0 && TimeDelta::try_hours(*n).is_some())
            && leads.iter().collect::<std::collections::HashSet<_>>().len() == leads.len(),
        "invalid or duplicate forecast leads",
    )?;
    let leads: Vec<_> = leads
        .into_iter()
        .filter(|lead| {
            cycle
                .checked_add_signed(TimeDelta::hours(*lead))
                .is_some_and(|at| request.range.contains(at.date_naive()))
        })
        .collect();
    for (index, lead) in leads.iter().copied().enumerate() {
        let last = clock
            .lock()
            .map_err(|_| failure(StreamFailure::Local, "provider pacing lock poisoned"))?
            .get(&request.source)
            .copied();
        options.pace_for(last, default_delay)?;
        if let Some(progress) = options.requesting_lead {
            progress(lead, index, leads.len());
        }
        options.check()?;
        let downloaded = download(public, cycle, lead, bbox);
        clock
            .lock()
            .map_err(|_| failure(StreamFailure::Local, "provider pacing lock poisoned"))?
            .insert(request.source, Instant::now());
        let DownloadedSource {
            bytes,
            supporting_receipts,
            mut source_artifacts,
        } = downloaded?;
        let (batches, artifact) = with_file(&bytes, scratch, options, |path| parse(path, bbox))?;
        for b in &batches {
            check_valid(
                b.dataset
                    .attributes
                    .get("cycle")
                    .and_then(|c| c.parse::<DateTime<Utc>>().ok())
                    == Some(cycle)
                    && b.block.times.iter().all(|t| {
                        t.parse::<DateTime<Utc>>().ok() == Some(cycle + TimeDelta::hours(lead))
                    }),
                "forecast source cycle or lead differs from request",
            )?;
        }
        let mut source = native_source(
            request,
            request.range,
            format!("{:?}/{}/+{lead}h", request.source, cycle.to_rfc3339()),
            SourceKind::Data,
            &bytes,
            Some(lead),
            batches,
        )?;
        source.supporting_receipts = supporting_receipts;
        source_artifacts.push(artifact);
        source.source_artifacts = source_artifacts;
        sink(source)?;
    }
    Ok(())
}

pub(crate) fn check_valid(condition: bool, message: &str) -> std::result::Result<(), StreamError> {
    if condition {
        Ok(())
    } else {
        Err(failure(StreamFailure::Invalid, message))
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::http::test_support::{response, server};
    use super::*;
    use std::cell::Cell;
    fn directory() -> tempfile::TempDir {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/native-intake-tests");
        std::fs::create_dir_all(&path).unwrap();
        tempfile::tempdir_in(path).unwrap()
    }
    fn request(source: Source, start: &str, end: &str) -> Request {
        let mut request = Request::new(
            source,
            DateRange::new(start.parse().unwrap(), end.parse().unwrap()).unwrap(),
        );
        request.stations = vec!["123".into()];
        request
    }
    #[test]
    fn accepted_independent_sources_survive_provider_failure_and_cancellation() {
        let scratch = directory();
        let (endpoint, worker) = server(vec![
            response("200 OK", &[], b"<DataTable/>"),
            response("404 Not Found", &[], b""),
        ]);
        let client = NativeClient::new(ProviderEndpoints {
            ana: endpoint,
            ..Default::default()
        });
        let request = request(Source::AnaXml, "2026-10-01", "2026-10-02");
        let options = NativeOptions {
            window_days: 1,
            ..Default::default()
        };
        let mut receipts = vec![];
        let error = client
            .fetch(&request, &options, scratch.path(), |s| {
                receipts.push(s.receipt);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.kind, StreamFailure::Unavailable);
        assert_eq!(error.completed_sources, 1);
        assert_eq!(receipts[0].byte_length, 12);
        assert_eq!(
            receipts[0].sha256,
            format!("{:x}", Sha256::digest(b"<DataTable/>"))
        );
        assert_eq!(receipts[0].request_range.start.to_string(), "2026-10-01");
        worker.join().unwrap();
        let (endpoint, worker) = server(vec![response("200 OK", &[], b"<DataTable/>")]);
        let client = NativeClient::new(ProviderEndpoints {
            ana: endpoint,
            ..Default::default()
        });
        let cancelled = Cell::new(false);
        let check = || cancelled.get();
        let options = NativeOptions {
            window_days: 1,
            cancelled: Some(&check),
            ..Default::default()
        };
        let error = client
            .fetch(&request, &options, scratch.path(), |_| {
                cancelled.set(true);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(
            (error.kind, error.completed_sources),
            (StreamFailure::Cancelled, 1)
        );
        worker.join().unwrap();
    }
    #[test]
    fn sink_failure_and_invalid_response_do_not_claim_completion() {
        let scratch = directory();
        for (body, sink_failure, kind) in [
            (b"<DataTable/>".as_slice(), true, StreamFailure::Sink),
            (b"<html/>".as_slice(), false, StreamFailure::Invalid),
        ] {
            let (endpoint, worker) = server(vec![response("200 OK", &[], body)]);
            let client = NativeClient::new(ProviderEndpoints {
                ana: endpoint,
                ..Default::default()
            });
            let error = client
                .fetch(
                    &request(Source::AnaXml, "2026-10-01", "2026-10-01"),
                    &Default::default(),
                    scratch.path(),
                    |_| {
                        assert!(sink_failure);
                        anyhow::bail!("local publication failed")
                    },
                )
                .unwrap_err();
            assert_eq!((error.kind, error.completed_sources), (kind, 0));
            worker.join().unwrap();
        }
    }
    #[test]
    fn import_receipt_is_the_original_file_and_equivalent_offsets_deduplicate() {
        let scratch = directory();
        let bytes=br#"[["2026-10-01T12:00:00-03:00",0],["2026-10-01T15:00:00Z",0],["2026-10-01T16:00:00Z",null]]"#;
        let path = scratch.path().join("source.json");
        std::fs::write(&path, bytes).unwrap();
        let mut request = request(Source::Bndmet, "2026-10-01", "2026-10-01");
        request.variables = vec!["precipitation".into()];
        import_native(&request, &path, "I175/123", scratch.path(), |source| {
            assert_eq!(
                source.receipt.sha256,
                format!("{:x}", Sha256::digest(bytes))
            );
            assert_eq!(source.receipt.byte_length, bytes.len() as u64);
            assert_eq!(source.batches[0].block.values, [Some(0.0), None]);
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    #[test]
    fn snapshot_hash_and_parser_use_the_same_owned_bytes_and_keep_filename() {
        let root = directory();
        let scratch = root.path().join("scratch");
        let source = root.path().join("measurements.json");
        let original = br#"[["2026-10-01T15:00:00Z",1.25]]"#;
        std::fs::write(&source, original).unwrap();
        let snapshot = SourceSnapshot::copy(&source, &scratch, &Default::default()).unwrap();
        assert_eq!(snapshot.path.file_name(), source.file_name());
        std::fs::write(&source, b"replaced while decoding").unwrap();
        let mut request = request(Source::Bndmet, "2026-10-01", "2026-10-01");
        request.variables = vec!["precipitation".into()];
        let mut batches = vec![];
        super::super::fetch::import_file_batches(&request, &snapshot.path, &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches[0].block.values, [Some(1.25)]);
        assert_eq!(snapshot.sha256, format!("{:x}", Sha256::digest(original)));
        assert_eq!(snapshot.byte_length, original.len() as u64);
        assert_eq!(std::fs::read(&source).unwrap(), b"replaced while decoding");
        drop(snapshot);
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
    #[test]
    fn snapshot_copy_cancellation_and_invalid_parse_remove_only_owned_staging() {
        let root = directory();
        let scratch = root.path().join("scratch");
        let source = root.path().join("source.json");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("unrelated"), b"keep").unwrap();
        let original = vec![b'x'; 200_000];
        std::fs::write(&source, &original).unwrap();
        let checks = Cell::new(0usize);
        let cancel = || {
            let count = checks.get();
            checks.set(count + 1);
            count >= 2
        };
        let options = NativeOptions {
            cancelled: Some(&cancel),
            ..Default::default()
        };
        let mut request = request(Source::Bndmet, "2026-10-01", "2026-10-01");
        request.variables = vec!["precipitation".into()];
        let error =
            import_native_with_options(&request, &source, "source", &scratch, &options, |_| {
                panic!("cancelled source reached sink")
            })
            .unwrap_err();
        assert_eq!(
            (error.kind, error.completed_sources),
            (StreamFailure::Cancelled, 0)
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 1);
        let error = import_native(&request, &source, "source", &scratch, |_| {
            panic!("invalid source reached sink")
        })
        .unwrap_err();
        assert_eq!(
            (error.kind, error.completed_sources),
            (StreamFailure::Invalid, 0)
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 1);
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read(scratch.join("unrelated")).unwrap(), b"keep");
    }
    #[test]
    fn accepted_import_keeps_source_snapshot_until_the_caller_releases_its_guard() {
        let root = directory();
        let scratch = root.path().join("scratch");
        let source = root.path().join("source.json");
        std::fs::write(&source, br#"[["2026-10-01T15:00:00Z",0]]"#).unwrap();
        let mut request = request(Source::Bndmet, "2026-10-01", "2026-10-01");
        request.variables = vec!["precipitation".into()];
        let mut guard = None;
        import_native(&request, &source, "input", &scratch, |source| {
            assert_eq!(source.source_artifacts.len(), 1);
            guard = source.source_artifacts.first().cloned();
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 1);
        drop(guard);
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
    #[test]
    fn cancellation_after_decoding_is_cancelled_before_sink_admission() {
        let root = directory();
        let scratch = root.path().join("scratch");
        let source = root.path().join("source.json");
        std::fs::write(&source, br#"[["2026-10-01T15:00:00Z",0]]"#).unwrap();
        let mut request = request(Source::Bndmet, "2026-10-01", "2026-10-01");
        request.variables = vec!["precipitation".into()];
        let checks = Cell::new(0usize);
        let cancel = || {
            let count = checks.get();
            checks.set(count + 1);
            count >= 3
        };
        let options = NativeOptions {
            cancelled: Some(&cancel),
            ..Default::default()
        };
        let error =
            import_native_with_options(&request, &source, "input", &scratch, &options, |_| {
                panic!("cancelled source reached sink")
            })
            .unwrap_err();
        assert_eq!(
            (error.kind, error.completed_sources),
            (StreamFailure::Cancelled, 0)
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
    #[test]
    fn ecmwf_index_and_payload_have_separate_receipts_and_transient_artifacts() {
        let root = directory();
        let fixture = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/forecast/ecmwf.grib2"),
        )
        .unwrap();
        let length = u64::from_be_bytes(fixture[8..16].try_into().unwrap()) as usize;
        let bytes = &fixture[..length];
        let index = format!(r#"{{"param":"tp","levtype":"sfc","_offset":0,"_length":{length}}}"#);
        let range = format!("bytes 0-{}/{}", length - 1, length);
        let (endpoint, worker) = server(vec![
            response("200 OK", &[], index.as_bytes()),
            response("206 Partial Content", &[("Content-Range", &range)], bytes),
        ]);
        let client = NativeClient::new(ProviderEndpoints {
            ecmwf: endpoint,
            ..Default::default()
        });
        let mut request = request(Source::Ecmwf, "2026-07-20", "2026-07-20");
        request.cycle = Some("2026-07-20T00:00:00Z".parse().unwrap());
        request.bbox = Some([-0.1, -0.1, 0.35, 0.35]);
        let options = NativeOptions {
            forecast_leads: Some(vec![3]),
            ..Default::default()
        };
        let mut sources = vec![];
        let report = client
            .fetch(&request, &options, root.path(), |source| {
                sources.push(source);
                Ok(())
            })
            .unwrap();
        worker.join().unwrap();
        assert_eq!(report.completed_sources, 1);
        assert_eq!(
            sources[0].receipt.sha256,
            format!("{:x}", Sha256::digest(bytes))
        );
        assert_eq!(
            sources[0].supporting_receipts[0].sha256,
            format!("{:x}", Sha256::digest(index.as_bytes()))
        );
        assert_eq!(sources[0].supporting_receipts[0].kind, SourceKind::Catalog);
        assert_eq!(sources[0].source_artifacts.len(), 2);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
        drop(sources);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn noaa_pacing_reuses_the_client_clock_and_is_cooperatively_cancelled() {
        let root = directory();
        let client = NativeClient::default();
        client
            .request_clock
            .lock()
            .unwrap()
            .insert(Source::Noaa, Instant::now());
        let mut request = request(Source::Noaa, "2026-07-20", "2026-07-20");
        request.cycle = Some("2026-07-20T00:00:00Z".parse().unwrap());
        request.bbox = Some([0.0, 0.0, 1.0, 1.0]);
        let checks = Cell::new(0);
        let cancelled = || {
            let count = checks.get();
            checks.set(count + 1);
            count >= 2
        };
        let progress = |_, _, _| panic!("request started before pacing was cancelled");
        let options = NativeOptions {
            minimum_delay: Some(Duration::from_secs(3600)),
            forecast_leads: Some(vec![3]),
            cancelled: Some(&cancelled),
            requesting_lead: Some(&progress),
            ..Default::default()
        };
        let error = client
            .fetch(&request, &options, root.path(), |_| {
                panic!("cancelled request reached sink")
            })
            .unwrap_err();
        assert_eq!(
            (error.kind, error.completed_sources),
            (StreamFailure::Cancelled, 0)
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

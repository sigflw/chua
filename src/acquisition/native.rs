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
    pub cycle: Option<DateTime<Utc>>,
    pub lead_hours: Option<i64>,
    pub intervals: Vec<SourceInterval>,
}
#[derive(Clone, Debug)]
pub struct NativeSource {
    pub receipt: SourceReceipt,
    pub batches: Vec<Batch>,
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
        if let Some(last) = last {
            while last.elapsed() < self.minimum_delay.unwrap_or_default() {
                self.check()?;
                std::thread::sleep(
                    Duration::from_millis(100).min(
                        self.minimum_delay
                            .unwrap_or_default()
                            .saturating_sub(last.elapsed()),
                    ),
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
pub struct NativeClient {
    endpoints: ProviderEndpoints,
}
impl Default for NativeClient {
    fn default() -> Self {
        Self::new(ProviderEndpoints::default())
    }
}
impl NativeClient {
    pub fn new(endpoints: ProviderEndpoints) -> Self {
        Self { endpoints }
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
        // Protected credentials must never follow generic HTTP redirects.
        let client = http::client_with_timeout(Duration::from_secs(10), options.timeout, false)
            .map_err(|e| failure(StreamFailure::Local, e))?;
        let public = http::client_with_timeout(Duration::from_secs(10), options.timeout, true)
            .map_err(|e| failure(StreamFailure::Local, e))?;
        let route = NativeRoute {
            request,
            options,
            scratch,
            client: &client,
            public: &public,
            endpoints: &self.endpoints,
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
    parse: impl FnOnce(&Path) -> Result<Vec<Batch>>,
) -> std::result::Result<Vec<Batch>, StreamError> {
    let mut file =
        tempfile::NamedTempFile::new_in(scratch).map_err(|e| failure(StreamFailure::Local, e))?;
    file.write_all(bytes)
        .map_err(|e| failure(StreamFailure::Local, e))?;
    parse(file.path()).map_err(|e| failure(StreamFailure::Invalid, e))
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
        selected.push(batch);
    }
    Ok(NativeSource {
        receipt: SourceReceipt {
            source: request.source,
            identity,
            kind,
            sha256,
            byte_length,
            request_range: range,
            cycle: request
                .cycle
                .filter(|_| matches!(request.source, Source::Ecmwf | Source::Noaa)),
            lead_hours: lead,
            intervals,
        },
        batches: selected,
    })
}
/// Import without rewriting the user's file or creating a collection. Identity
/// is explicit because a temporary pathname is not a durable source identity.
pub fn import_native(
    request: &Request,
    path: &Path,
    identity: &str,
    mut sink: impl FnMut(NativeSource) -> Result<()>,
) -> std::result::Result<StreamReport, StreamError> {
    request
        .validate()
        .map_err(|e| failure(StreamFailure::Invalid, e))?;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| failure(StreamFailure::Local, e))?;
    let mut digest = Sha256::new();
    let mut length = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| failure(StreamFailure::Local, e))?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
        length += n as u64;
    }

    let mut batches = vec![];
    super::fetch::import_file_batches(request, path, &mut |b| {
        batches.push(b);
        Ok(())
    })
    .map_err(|e| failure(StreamFailure::Invalid, e))?;
    let source = native_source_with_digest(
        request,
        request.range,
        identity.into(),
        SourceKind::Data,
        format!("{:x}", digest.finalize()),
        length,
        None,
        batches,
    )?;
    sink(source).map_err(|e| failure(StreamFailure::Sink, e))?;
    Ok(StreamReport {
        completed_sources: 1,
    })
}

pub(crate) struct NativeRoute<'a, 'b> {
    pub request: &'a Request,
    pub options: &'a NativeOptions<'b>,
    pub scratch: &'a Path,
    pub client: &'a reqwest::blocking::Client,
    pub public: &'a reqwest::blocking::Client,
    pub endpoints: &'a ProviderEndpoints,
    pub sink: &'a mut dyn FnMut(NativeSource) -> std::result::Result<(), StreamError>,
}
/// Preserve the collection API while sharing the native request path.
pub(crate) fn collect_fetch(
    request: &Request,
    scratch: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    NativeClient::default().fetch(request, &NativeOptions::default(), scratch, |source| {
        for batch in source.batches {
            emit(batch)?;
        }
        Ok(())
    })?;
    Ok(vec![])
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
    ) -> std::result::Result<Vec<u8>, http::ProviderError>,
    parse: impl Fn(&Path, [f64; 4]) -> Result<Vec<Batch>>,
    default_delay: Duration,
) -> std::result::Result<(), StreamError> {
    let NativeRoute {
        request,
        options,
        scratch,
        public,
        sink,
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
    let mut last: Option<Instant> = None;
    for (index, lead) in leads.iter().copied().enumerate() {
        if let Some(last) = last {
            let delay = options.minimum_delay.unwrap_or(default_delay);
            while last.elapsed() < delay {
                options.check()?;
                std::thread::sleep(
                    Duration::from_millis(100).min(delay.saturating_sub(last.elapsed())),
                );
            }
        }
        options.check()?;
        if let Some(progress) = options.requesting_lead {
            progress(lead, index, leads.len());
        }
        options.check()?;
        let bytes = download(public, cycle, lead, bbox)?;
        last = Some(Instant::now());
        let batches = with_file(&bytes, scratch, |path| parse(path, bbox))?;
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
        sink(native_source(
            request,
            request.range,
            format!("{:?}/{}/+{lead}h", request.source, cycle.to_rfc3339()),
            SourceKind::Data,
            &bytes,
            Some(lead),
            batches,
        )?)?;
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
        request.variables = vec!["rain".into()];
        import_native(&request, &path, "I175/123", |source| {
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
}

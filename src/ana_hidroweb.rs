use std::{
    io::Read,
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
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

use crate::db;

const PORTAL: &str = "https://www.snirh.gov.br/hidroweb/";
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

pub(crate) struct PortalConfig {
    pub(crate) signing_key: Vec<u8>,
    pub(crate) issuer: String,
    pub(crate) permissions: Vec<String>,
}

#[derive(Default)]
pub(crate) struct RequestRateLimiter {
    last_start: Option<Instant>,
}

impl RequestRateLimiter {
    pub(crate) fn wait(&mut self) {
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
pub(crate) struct BoundedBodyError {
    pub(crate) bytes_read: u64,
    pub(crate) message: &'static str,
}

impl std::fmt::Display for BoundedBodyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for BoundedBodyError {}

impl BoundedBodyError {
    pub(crate) fn retryable(&self) -> bool {
        matches!(
            self.message,
            "response body read failed" | "response ended before its declared content length"
        )
    }
}

pub(crate) fn portal_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Mozilla/5.0 (compatible; ana-observations/0.1)")
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()?)
}

impl PortalConfig {
    pub(crate) fn load(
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

    pub(crate) fn authorization(&self) -> Result<String> {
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

pub(crate) fn fetch_public_text(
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
pub(crate) fn fetch_public_authenticated_json(
    connection: &Connection,
    client: &Client,
    portal: &PortalConfig,
    request_id: &str,
    manifest_id: Option<i64>,
    limiter: &mut RequestRateLimiter,
    url: &str,
    limit: u64,
    context: &str,
) -> Result<Vec<u8>> {
    for attempt_number in 1..=3 {
        limiter.wait();
        let attempt = match manifest_id {
            Some(manifest_id) => db::begin_attempt(
                connection,
                request_id,
                manifest_id,
                url,
                attempt_number,
                None,
            )?,
            None => db::begin_unlinked_attempt(connection, request_id, "GET", url, attempt_number)?,
        };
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

pub(crate) fn read_bounded_response(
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

pub(crate) fn is_transient_status(status: StatusCode) -> bool {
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

pub(crate) fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value)
}

pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let time = httpdate::parse_http_date(value).ok()?;
    Some(time.duration_since(SystemTime::now()).unwrap_or_default())
}

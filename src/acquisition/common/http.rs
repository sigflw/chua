use anyhow::{Context, ensure};
use reqwest::{
    StatusCode,
    blocking::{Client, RequestBuilder, Response},
};
use std::{error::Error, io::Read, time::Duration};
#[derive(Debug)]
pub(crate) enum ProviderError {
    Authentication(StatusCode),
    Unavailable(String),
    Invalid(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication(status) => write!(f, "provider HTTP {status}"),
            Self::Unavailable(message) | Self::Invalid(message) => f.write_str(message),
        }
    }
}

pub(crate) fn send(request: RequestBuilder) -> Result<Response, ProviderError> {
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
pub(crate) fn check_status(response: Response) -> Result<Response, ProviderError> {
    let status = response.status();
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(ProviderError::Authentication(status));
    }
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
pub(crate) fn read_response(response: Response, limit: u64) -> Result<Vec<u8>, ProviderError> {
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
/// Install a completed response beside its destination so replacement is atomic.
pub(crate) fn install_archive(
    response: Response,
    path: &std::path::Path,
    limit: u64,
) -> anyhow::Result<()> {
    use std::io::Write;
    let expected = response.content_length();
    ensure!(
        expected.is_none_or(|size| size <= limit),
        "provider archive exceeds download limit"
    );
    let parent = path.parent().context("archive path has no parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = std::io::copy(&mut response.take(limit.saturating_add(1)), &mut tmp)?;
    ensure!(bytes <= limit, "provider archive exceeds download limit");
    ensure!(
        expected.is_none_or(|size| bytes == size),
        "incomplete archive response"
    );
    tmp.flush()?;
    tmp.persist(path)?;
    Ok(())
}
impl std::error::Error for ProviderError {}
pub(crate) fn credential(name: &str, prefix: &str) -> anyhow::Result<reqwest::header::HeaderValue> {
    let value = std::env::var(name).with_context(|| format!("set {name} for this source"))?;
    ensure!(!value.trim().is_empty(), "empty {name}");
    let mut header = reqwest::header::HeaderValue::from_str(&format!("{prefix}{}", value.trim()))
        .with_context(|| format!("invalid {name}"))?;
    header.set_sensitive(true);
    Ok(header)
}
pub(crate) fn client(connect: u64, timeout: u64, redirects: bool) -> anyhow::Result<Client> {
    client_with_timeout(
        Duration::from_secs(connect),
        Duration::from_secs(timeout),
        redirects,
    )
}
pub(crate) fn client_with_timeout(
    connect: Duration,
    timeout: Duration,
    redirects: bool,
) -> anyhow::Result<Client> {
    Ok(Client::builder()
        .connect_timeout(connect)
        .timeout(timeout)
        .user_agent("chua/0.1")
        .redirect(if redirects {
            reqwest::redirect::Policy::limited(10)
        } else {
            reqwest::redirect::Policy::none()
        })
        .build()?)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    pub fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        )
        .into_bytes();
        for (key, value) in headers {
            bytes.extend_from_slice(format!("{key}: {value}\r\n").as_bytes());
        }
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(body);
        bytes
    }
    pub fn server(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<Vec<String>>>) {
        server_with_timeout(responses, Duration::from_secs(5))
    }
    pub fn server_with_timeout(
        responses: Vec<Vec<u8>>,
        timeout: Duration,
    ) -> (String, thread::JoinHandle<Vec<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let deadline = Instant::now() + timeout;
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(error) => panic!("mock request did not arrive: {error}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                requests.push(
                    BufReader::new(&socket)
                        .lines()
                        .map(Result::unwrap)
                        .take_while(|s| !s.is_empty())
                        .collect(),
                );
                socket.write_all(&response).unwrap();
            }
            requests
        });
        (url, worker)
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    #[test]
    fn failed_transfers_preserve_last_complete_archive() -> anyhow::Result<()> {
        let dir = tempfile::tempdir_in("runs")?;
        let path = dir.path().join("archive.zip");
        std::fs::write(&path, b"old")?;
        let (url, worker) = test_support::server(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nx".to_vec(),
            test_support::response("200 OK", &[], b"large"),
            test_support::response("200 OK", &[], b"new"),
        ]);
        let client = client(2, 5, false)?;
        for _ in 0..2 {
            assert!(install_archive(send(client.get(&url))?, &path, 4).is_err());
            assert_eq!(std::fs::read(&path)?, b"old");
        }
        install_archive(send(client.get(&url))?, &path, 4)?;
        assert_eq!(std::fs::read(&path)?, b"new");
        worker.join().unwrap();
        Ok(())
    }
}

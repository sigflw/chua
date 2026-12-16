mod ana;
use anyhow::{Context, Result, bail, ensure};
use chua::store::Collection;
use clap::Args;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header::{
        ACCEPT_RANGES, ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HOST,
        HeaderValue, ORIGIN, RANGE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    },
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use percent_encoding::percent_decode_str;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, DatabaseName, OpenFlags};
use std::{
    convert::Infallible,
    fs::{self, File},
    io::{self, Seek, SeekFrom},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{io::AsyncReadExt, net::TcpListener};
use tokio_util::io::ReaderStream;

#[derive(Args)]
pub(super) struct Options {
    #[arg(long, default_value = "collection")]
    collection: PathBuf,
    /// Use a fixed loopback port. The default selects a free port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Print the URL without launching a browser.
    #[arg(long)]
    no_open: bool,
    /// Directory containing the built dashboard assets.
    #[arg(long)]
    assets: Option<PathBuf>,
}
impl Options {
    pub fn run(self) -> Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(self.serve())
    }

    async fn serve(self) -> Result<()> {
        let root = self
            .collection
            .canonicalize()
            .context("open collection folder")?;
        Collection::open(&root)?;
        let assets = asset_directory(self.assets)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.port))
            .await
            .context("start dashboard")?;
        let host = listener.local_addr()?.to_string();
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("generate dashboard session URL"))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let origin = format!("http://{host}");
        let url = format!("{origin}/{token}/index.html#collection");
        let site = Arc::new(Site {
            root,
            assets,
            host,
            origin,
            prefix: format!("/{token}/"),
        });
        println!("{url}");
        println!("Press Ctrl+C to stop the dashboard.");
        if !self.no_open {
            tokio::task::spawn_blocking(move || {
                if let Err(error) = webbrowser::open(&url) {
                    eprintln!("Could not open the browser ({error}). Open the URL above.");
                }
            });
        }
        loop {
            let (stream, _) = listener
                .accept()
                .await
                .context("accept dashboard connection")?;
            let site = Arc::clone(&site);
            // Idle keep-alive connections must not hold up other browser connections.
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let site = Arc::clone(&site);
                    async move {
                        let response = tokio::task::spawn_blocking(move || site.respond(&request))
                            .await
                            .unwrap_or_else(|_| {
                                text_response(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "Dashboard request failed.",
                                )
                            });
                        Ok::<_, Infallible>(response)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }
}

fn asset_directory(explicit: Option<PathBuf>) -> Result<PathBuf> {
    let path = if let Some(path) = explicit {
        path
    } else {
        let exe = std::env::current_exe()?;
        let packaged = exe
            .parent()
            .context("locate chua executable")?
            .join("dashboard");
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
        if packaged.is_dir() {
            packaged
        } else if exe.starts_with(checkout.join("target")) {
            checkout.join("web/dist")
        } else {
            bail!(
                "dashboard assets are missing; place dashboard/ beside chua or use --assets PATH"
            );
        }
    };
    ensure!(
        path.join("index.html").is_file() && path.join("chua_bg.wasm").is_file(),
        "dashboard assets are missing; build them with npm run build in web/, or use --assets PATH"
    );
    path.canonicalize().context("open dashboard assets")
}

struct Site {
    root: PathBuf,
    assets: PathBuf,
    host: String,
    origin: String,
    prefix: String,
}
type Body = UnsyncBoxBody<Bytes, io::Error>;
type Reply = Response<Body>;

fn full(data: Bytes) -> Body {
    Full::new(data)
        .map_err(|never| match never {})
        .boxed_unsync()
}
fn payload_response(code: StatusCode, mime: &'static str, data: impl Into<Bytes>) -> Reply {
    let data = data.into();
    Response::builder()
        .status(code)
        .header(CONTENT_TYPE, mime)
        .header(CONTENT_LENGTH, data.len())
        .body(full(data))
        .expect("valid payload response")
}
fn text_response(code: StatusCode, message: &'static str) -> Reply {
    payload_response(code, "text/plain; charset=utf-8", message)
}
impl Site {
    fn respond(&self, request: &Request<Incoming>) -> Reply {
        let mut response = match self.response(request) {
            Ok(response) => response,
            Err(_) => text_response(
                StatusCode::NOT_FOUND,
                "File unavailable. Refresh after collection writes finish.",
            ),
        };
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        if request.method() == Method::HEAD {
            *response.body_mut() = full(Bytes::new());
        }
        response
    }

    fn response(&self, request: &Request<Incoming>) -> Result<Reply> {
        if request
            .headers()
            .get(HOST)
            .is_none_or(|host| host != self.host.as_str())
            || request
                .headers()
                .get(ORIGIN)
                .is_some_and(|origin| origin != self.origin.as_str())
        {
            return Ok(text_response(StatusCode::FORBIDDEN, "Forbidden"));
        }
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            let mut response = text_response(StatusCode::METHOD_NOT_ALLOWED, "Use GET or HEAD");
            response
                .headers_mut()
                .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
            return Ok(response);
        }
        let url = request.uri().path();
        let Some(relative) = url.strip_prefix(&self.prefix) else {
            return Ok(text_response(StatusCode::NOT_FOUND, "Not found"));
        };
        let relative = percent_decode_str(relative).decode_utf8()?;
        ensure!(
            !relative.contains(['\\', ':', '\0'])
                && relative
                    .split('/')
                    .all(|p| !p.is_empty() && p != "." && p != ".."),
            "invalid path"
        );
        if let Some(route) = relative.strip_prefix("api/ana-inspection/") {
            return ana::response(&self.root, route, request.uri().query());
        }
        if let Some(name) = relative.strip_prefix("collection/") {
            self.collection_response(request, name)
        } else {
            let file = self.assets.join(relative.as_ref()).canonicalize()?;
            ensure!(file.starts_with(&self.assets), "outside dashboard assets");
            file_response(request, &file)
        }
    }

    fn collection_response(&self, request: &Request<Incoming>, name: &str) -> Result<Reply> {
        let lock = File::open(self.root.join(".write.lock"))?;
        lock.lock_shared()?;
        let path = self.root.join(name).canonicalize()?;
        ensure!(path.starts_with(&self.root), "outside collection");
        if name == "registry.sqlite" {
            let source = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let snapshot = tempfile::NamedTempFile::new()?;
            source.backup(DatabaseName::Main, snapshot.path(), None)?;
            return Ok(payload_response(
                StatusCode::OK,
                "application/octet-stream",
                fs::read(snapshot.path())?,
            ));
        }
        ensure!(
            name.starts_with("data/") && path.extension().is_some_and(|ext| ext == "nc"),
            "unsupported collection file"
        );
        let db = Connection::open_with_flags(
            self.root.join("registry.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let indexed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM artifact WHERE file=?1)",
            [name],
            |row| row.get(0),
        )?;
        ensure!(indexed, "unindexed collection file");
        // Open under the shared writer lock. Each response owns its file handle.
        file_response(request, &path)
    }
}

fn byte_range(value: &str, length: u64) -> Option<(u64, u64)> {
    if length == 0 {
        return None;
    }
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count = end.parse::<u64>().ok()?.min(length);
        return (count > 0).then_some((length - count, length - 1));
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        length.checked_sub(1)?
    } else {
        end.parse().ok()?
    };
    (start <= end && start < length).then_some((start, end.min(length - 1)))
}

fn file_response(request: &Request<Incoming>, path: &Path) -> Result<Reply> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mime = match path.extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    };
    let mut response = Response::builder()
        .header(CONTENT_TYPE, mime)
        .header(ACCEPT_RANGES, "bytes");
    let count = if let Some(value) = request.headers().get(RANGE) {
        let Some((start, end)) = value.to_str().ok().and_then(|v| byte_range(v, length)) else {
            let mut unsatisfiable =
                text_response(StatusCode::RANGE_NOT_SATISFIABLE, "Unsatisfiable range");
            unsatisfiable
                .headers_mut()
                .insert(CONTENT_RANGE, format!("bytes */{length}").parse()?);
            return Ok(unsatisfiable);
        };
        file.seek(SeekFrom::Start(start))?;
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(CONTENT_RANGE, format!("bytes {start}-{end}/{length}"));
        end - start + 1
    } else {
        length
    };
    // The open file handle and byte limit remain valid after dropping the writer lock.
    let file = tokio::fs::File::from_std(file);
    let stream = ReaderStream::new(file.take(count)).map(|chunk| chunk.map(Frame::data));
    Ok(response
        .header(CONTENT_LENGTH, count)
        .body(StreamBody::new(stream).boxed_unsync())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_windows_are_bounded_and_handle_empty_files() {
        assert_eq!(byte_range("bytes=2-4", 8), Some((2, 4)));
        assert_eq!(byte_range("bytes=2-99", 8), Some((2, 7)));
        assert_eq!(byte_range("bytes=2-", 8), Some((2, 7)));
        assert_eq!(byte_range("bytes=-3", 8), Some((5, 7)));
        for value in ["bytes=8-", "bytes=4-2", "bytes=-0", "bytes=0-1,4-5", "bad"] {
            assert_eq!(byte_range(value, 8), None, "{value}");
        }
        for value in ["bytes=0-", "bytes=-1", "bytes=0-1"] {
            assert_eq!(byte_range(value, 0), None);
        }
    }
}

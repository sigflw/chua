use anyhow::{Context, Result, bail, ensure};
use chua::store::Collection;
use clap::Args;
use percent_encoding::percent_decode_str;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, DatabaseName, OpenFlags};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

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
        let root = self
            .collection
            .canonicalize()
            .context("open collection folder")?;
        Collection::open(&root)?;
        let assets = asset_directory(self.assets)?;
        let server = Server::http(("127.0.0.1", self.port))
            .map_err(|e| anyhow::anyhow!("start dashboard: {e}"))?;
        let host = server.server_addr().to_string();
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("generate dashboard session URL"))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let site = Site {
            root,
            assets,
            host: host.clone(),
            prefix: format!("/{token}/"),
        };
        let url = format!("http://{host}/{token}/index.html#collection");
        println!("{url}");
        println!("Press Ctrl+C to stop the dashboard.");
        // Requests must be served before the browser starts loading its assets.
        let server = Arc::new(server);
        let site = Arc::new(site);
        for _ in 0..4 {
            let server = Arc::clone(&server);
            let site = Arc::clone(&site);
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    site.respond(request);
                }
            });
        }
        if !self.no_open
            && let Err(error) = webbrowser::open(&url)
        {
            eprintln!("Could not open the browser ({error}). Open the URL above.");
        }
        loop {
            std::thread::park();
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
    prefix: String,
}
type Body = Box<dyn Read + Send>;
type Reply = Response<Body>;

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("valid HTTP header")
}
fn text_response(code: u16, message: &str) -> Reply {
    Response::from_string(message)
        .with_status_code(StatusCode(code))
        .boxed()
}
fn request_header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}
impl Site {
    fn respond(&self, request: Request) {
        let response = match self.response(&request) {
            Ok(response) => response,
            Err(_) => text_response(
                404,
                "File unavailable. Refresh after collection writes finish.",
            ),
        };
        let response = response
            .with_header(header("Cache-Control", "no-store"))
            .with_header(header("Referrer-Policy", "no-referrer"))
            .with_header(header("X-Content-Type-Options", "nosniff"));
        // Switching collections or closing the browser can end a response early.
        let _ = request.respond(response);
    }

    fn response(&self, request: &Request) -> Result<Reply> {
        if request_header(request, "Host") != Some(self.host.as_str())
            || request_header(request, "Origin")
                .is_some_and(|origin| origin != format!("http://{}", self.host))
        {
            return Ok(text_response(403, "Forbidden"));
        }
        if !matches!(request.method(), Method::Get | Method::Head) {
            return Ok(
                text_response(405, "Use GET or HEAD").with_header(header("Allow", "GET, HEAD"))
            );
        }
        let url = request.url().split('?').next().unwrap_or("");
        let Some(relative) = url.strip_prefix(&self.prefix) else {
            return Ok(text_response(404, "Not found"));
        };
        let relative = percent_decode_str(relative).decode_utf8()?;
        ensure!(
            !relative.contains(['\\', ':', '\0'])
                && relative
                    .split('/')
                    .all(|p| !p.is_empty() && p != "." && p != ".."),
            "invalid path"
        );
        if let Some(name) = relative.strip_prefix("collection/") {
            self.collection_response(request, name)
        } else {
            let file = self.assets.join(relative.as_ref()).canonicalize()?;
            ensure!(file.starts_with(&self.assets), "outside dashboard assets");
            file_response(request, &file)
        }
    }

    fn collection_response(&self, request: &Request, name: &str) -> Result<Reply> {
        let lock = File::open(self.root.join(".write.lock"))?;
        lock.lock_shared()?;
        let path = self.root.join(name).canonicalize()?;
        ensure!(path.starts_with(&self.root), "outside collection");
        if name == "registry.sqlite" {
            let source = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let snapshot = tempfile::NamedTempFile::new()?;
            source.backup(DatabaseName::Main, snapshot.path(), None)?;
            return Ok(Response::from_data(fs::read(snapshot.path())?)
                .with_header(header("Content-Type", "application/octet-stream"))
                .boxed());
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

fn file_response(request: &Request, path: &Path) -> Result<Reply> {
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
    let response = if let Some(value) = request_header(request, "Range") {
        let Some((start, end)) = byte_range(value, length) else {
            return Ok(text_response(416, "Unsatisfiable range")
                .with_header(header("Content-Range", &format!("bytes */{length}"))));
        };
        file.seek(SeekFrom::Start(start))?;
        let count = usize::try_from(end - start + 1)?;
        Response::new(
            StatusCode(206),
            vec![header(
                "Content-Range",
                &format!("bytes {start}-{end}/{length}"),
            )],
            Box::new(file.take(count as u64)) as Body,
            Some(count),
            None,
        )
    } else {
        Response::new(
            StatusCode(200),
            vec![],
            Box::new(file) as Body,
            Some(usize::try_from(length)?),
            None,
        )
    };
    Ok(response
        .with_header(header("Content-Type", mime))
        .with_header(header("Accept-Ranges", "bytes")))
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

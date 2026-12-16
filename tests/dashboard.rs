use chua::{
    acquisition::{self, DateRange, Request, Source},
    store::Collection,
};
use reqwest::blocking::Client;
use rusqlite::Connection;
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::Barrier,
    thread,
    time::Duration,
};

struct Dashboard(Child);
impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn cli_serves_only_the_selected_collection_and_committed_registry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::create_dir_all(root.join("runs")).unwrap();
    let temporary = tempfile::tempdir_in(root.join("runs")).unwrap();
    let collection = temporary.path().join("collection");
    let assets = temporary.path().join("assets");
    fs::create_dir(&assets).unwrap();
    fs::write(assets.join("index.html"), "<html>dashboard</html>").unwrap();
    fs::write(assets.join("chua_bg.wasm"), b"wasm").unwrap();
    let mut c = Collection::create(&collection).unwrap();
    let date = "2025-01-01".parse().unwrap();
    let mut request = Request::new(Source::InmetAutomatic, DateRange::new(date, date).unwrap());
    request.variables = vec!["precipitation".into()];
    acquisition::import_file(
        &mut c,
        &request,
        &root.join("tests/fixtures/inmet-2025-a001.csv"),
    )
    .unwrap();
    let artifact = c.files(None).unwrap()[0].path.clone();
    fs::write(collection.join("data/unindexed.nc"), b"unindexed").unwrap();
    drop(c);
    // Keep a committed change in the WAL so copying registry.sqlite alone would lose it.
    let db = Connection::open(collection.join("registry.sqlite")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; UPDATE station SET name='Committed WAL name';")
        .unwrap();
    let original_registry = fs::read(collection.join("registry.sqlite")).unwrap();
    let original_data = fs::read(collection.join(&artifact)).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_chua"))
        .args(["dashboard", "--no-open", "--collection"])
        .arg(&collection)
        .arg("--assets")
        .arg(&assets)
        .env("TMPDIR", temporary.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut dashboard = Dashboard(child);
    let mut line = String::new();
    BufReader::new(dashboard.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.starts_with("http://127.0.0.1:"), "{line}");
    let index = line.trim().split('#').next().unwrap();
    let base = index.strip_suffix("index.html").unwrap();
    // Browsers load several assets in parallel and keep those connections alive.
    let wasm = format!("{base}chua_bg.wasm");
    let resources = [(index, "<html>dashboard</html>"), (wasm.as_str(), "wasm")];
    let clients: Vec<_> = (0..16)
        .map(|_| {
            Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap()
        })
        .collect();
    let start = Barrier::new(clients.len());
    thread::scope(|scope| {
        for (i, client) in clients.iter().enumerate() {
            let (url, expected) = resources[i % resources.len()];
            let start = &start;
            scope.spawn(move || {
                start.wait();
                let response = client.get(url).send().unwrap().error_for_status().unwrap();
                assert_eq!(response.text().unwrap(), expected);
            });
        }
    });
    drop(clients);
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        client.get(index).send().unwrap().text().unwrap(),
        "<html>dashboard</html>"
    );
    let url = format!(
        "{base}collection/{}",
        artifact.to_str().unwrap().replace('\\', "/")
    );
    let response = client
        .get(&url)
        .header("Range", "bytes=1-15")
        .send()
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.bytes().unwrap().as_ref(), &original_data[1..16]);
    let response = client.head(&url).send().unwrap();
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert_eq!(
        response.headers()["content-length"],
        original_data.len().to_string()
    );
    assert!(response.bytes().unwrap().is_empty());
    assert_eq!(
        client
            .get(&url)
            .header("Range", "bytes=9999999999-")
            .send()
            .unwrap()
            .status(),
        416
    );
    assert_eq!(client.post(index).send().unwrap().status(), 405);
    assert_eq!(
        client
            .get(index)
            .header("Host", "example.com")
            .send()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(index)
            .header("Origin", "https://example.com")
            .send()
            .unwrap()
            .status(),
        403
    );
    for name in [
        "collection/.write.lock",
        "collection/downloads/key",
        "%2e%2e/Cargo.toml",
        "collection/data%5c..%5cregistry.sqlite",
        "collection/data/unindexed.nc",
    ] {
        assert_eq!(
            client.get(format!("{base}{name}")).send().unwrap().status(),
            404,
            "{name}"
        );
    }
    let wrong_token = index.replacen(base.split('/').nth(3).unwrap(), "unknown", 1);
    assert_eq!(client.get(wrong_token).send().unwrap().status(), 404);
    let response = client
        .get(format!("{base}collection/registry.sqlite"))
        .send()
        .unwrap();
    let snapshot = temporary.path().join("snapshot.sqlite");
    fs::write(&snapshot, response.bytes().unwrap()).unwrap();
    let name: String = Connection::open(snapshot)
        .unwrap()
        .query_row("SELECT name FROM station", [], |row| row.get(0))
        .unwrap();
    assert_eq!(name, "Committed WAL name");
    assert_eq!(
        fs::read(collection.join("registry.sqlite")).unwrap(),
        original_registry
    );
    assert_eq!(fs::read(collection.join(artifact)).unwrap(), original_data);
}

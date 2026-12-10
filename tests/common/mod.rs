//! Shared tooling for the phase 1 integration tests.
//!
//! Every integration test binary compiles this module separately, so items that
//! a given binary does not use are allowed to stay unused.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arxide::config::{Config, ConfigOverrides, MapEnv};
use arxide::db::{BlockingGate, Db};
use arxide::domain::identity::AnonymousAdapter;
use arxide::domain::{CategoryInput, PaperInput};
use arxide::web::AppState;
use arxide::web::session::{SESSION_COOKIE_NAME, SessionKeyRing, SessionStore};
use axum::http::{HeaderMap, HeaderValue, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::OptionalExtension;
use tempfile::TempDir;

/// A migrated database inside a temporary directory.
pub struct TempDb {
    db: Db,
    dir: TempDir,
    path: PathBuf,
}

impl TempDb {
    /// Create a temporary directory, open the database and migrate it.
    pub fn new() -> Self {
        Self::with_pool_size(2)
    }

    /// Same as [`TempDb::new`] with an explicit reader pool size.
    pub fn with_pool_size(pool_size: usize) -> Self {
        let dir = tempfile::tempdir().expect("create temporary directory");
        let path = dir.path().join("arxide.db");
        let db = Db::open_path(&path, pool_size).expect("open temporary database");
        db.migrate().expect("migrate temporary database");
        Self { db, dir, path }
    }

    /// The database handle.
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Path of the database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Path of the temporary directory.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }
}

impl Default for TempDb {
    fn default() -> Self {
        Self::new()
    }
}

/// Copy the repository `migrations/` directory into `destination`.
pub fn copy_migrations(destination: &Path) -> Vec<PathBuf> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    std::fs::create_dir_all(destination).expect("create migrations directory");
    let mut copied = Vec::new();
    for entry in std::fs::read_dir(&source).expect("read migrations directory") {
        let entry = entry.expect("read migrations directory entry");
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let target = destination.join(entry.file_name());
        std::fs::copy(&path, &target).expect("copy migration file");
        copied.push(target);
    }
    copied.sort();
    copied
}

/// A deterministic paper input for corpus tests.
pub fn sample_paper(arxiv_id: &str) -> PaperInput {
    PaperInput {
        arxiv_id: arxiv_id.to_string(),
        version: 1,
        title: format!("Title of {arxiv_id}"),
        abstract_text: format!("Abstract of {arxiv_id} about diffusion models."),
        submitted_at: 1_700_000_000,
        updated_at: 1_700_000_100,
        abs_url: format!("https://arxiv.org/abs/{arxiv_id}"),
        pdf_url: format!("https://arxiv.org/pdf/{arxiv_id}v1"),
        authors: vec!["Ada Lovelace".to_string(), "Alan Turing".to_string()],
        categories: vec![
            CategoryInput {
                code: "cs.CV".to_string(),
                name: None,
                is_primary: true,
            },
            CategoryInput {
                code: "cs.LG".to_string(),
                name: None,
                is_primary: false,
            },
        ],
    }
}

/// Number of rows in `table`.
pub fn count_rows(db: &Db, table: &str) -> i64 {
    db.read(|connection| {
        Ok(
            connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?,
        )
    })
    .expect("count rows")
}

/// Current corpus generation.
pub fn corpus_generation(db: &Db) -> i64 {
    db.read(|connection| {
        Ok(connection.query_row(
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?)
    })
    .expect("read corpus generation")
}

/// The FTS document of `paper_id`, when present.
pub fn fts_document(db: &Db, paper_id: i64) -> Option<(String, String, String, String)> {
    db.read(|connection| {
        Ok(connection
            .query_row(
                "SELECT title, authors, abstract, categories FROM paper_fts WHERE rowid = ?1",
                [paper_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?)
    })
    .expect("read fts document")
}

/// Surrogate id of the paper with `arxiv_id`, when present.
pub fn paper_id(db: &Db, arxiv_id: &str) -> Option<i64> {
    db.read(|connection| {
        Ok(connection
            .query_row(
                "SELECT paper_id FROM papers WHERE arxiv_id = ?1",
                [arxiv_id],
                |row| row.get(0),
            )
            .optional()?)
    })
    .expect("read paper id")
}

/// Every `type:name` object of `sqlite_master`.
pub fn schema_objects(db: &Db) -> BTreeSet<String> {
    db.read(|connection| {
        let mut statement = connection.prepare("SELECT type, name FROM sqlite_master")?;
        let rows = statement.query_map([], |row| {
            Ok(format!(
                "{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ))
        })?;
        let mut objects = BTreeSet::new();
        for row in rows {
            objects.insert(row?);
        }
        Ok(objects)
    })
    .expect("read schema objects")
}

/// A base64url session signing key of 32 bytes filled with `seed`.
pub fn session_key(seed: u8) -> String {
    URL_SAFE_NO_PAD.encode([seed; 32])
}

/// A `SESSION_SECRET` key ring built from `(key id, seed)` pairs.
pub fn session_key_ring(entries: &[(&str, u8)]) -> String {
    entries
        .iter()
        .map(|(id, seed)| format!("{id}={}", session_key(*seed)))
        .collect::<Vec<_>>()
        .join(",")
}

/// Configuration for a web test inside `dir`; `extra` overrides the defaults.
pub fn web_config(dir: &Path, extra: &[(&str, &str)]) -> Config {
    let mut env = MapEnv::new()
        .with("DATA_DIR", dir.display().to_string())
        .with("DATABASE_PATH", dir.join("arxide.db").display().to_string())
        .with("BIND_ADDR", "127.0.0.1:0")
        .with("SESSION_SECRET", session_key_ring(&[("k1", 1)]));
    for (key, value) in extra {
        env = env.with(*key, *value);
    }
    Config::from_sources(&ConfigOverrides::default(), &env, None).expect("test configuration")
}

/// Apply the migrations to the database of `config`; `arxide serve` itself
/// refuses to start on a schema that is not current.
pub fn migrate_database(config: &Config) {
    let db = Db::open(config).expect("open the database for migration");
    db.migrate().expect("migrate the database");
}

/// Real TCP server backed by the caller's temporary database.
pub struct RunningServer {
    pub addr: SocketAddr,
    pub db: Arc<Db>,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<arxide::Result<()>>,
}

impl RunningServer {
    pub async fn start(config: Config) -> Self {
        migrate_database(&config);
        let server = arxide::web::server::prepare(Arc::new(config))
            .await
            .expect("prepare server");
        let addr = server.local_addr();
        let db = Arc::clone(&server.state().db);
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(server.run(async move {
            let _ = stop.await;
        }));
        Self {
            addr,
            db,
            shutdown,
            task,
        }
    }

    pub async fn stop(self) {
        self.shutdown.send(()).expect("stop test server");
        self.task.await.expect("server task").expect("run server");
    }
}

/// A migrated database and an [`AppState`] without an instance lock.
pub fn web_state(config: Config, keys: SessionKeyRing) -> (AppState, Arc<Db>) {
    let config = Arc::new(config);
    let db = Arc::new(Db::open(&config).expect("open test database"));
    db.migrate().expect("migrate test database");
    let state = AppState {
        config: Arc::clone(&config),
        db: Arc::clone(&db),
        gate: BlockingGate::new(config.db_pool_size),
        sessions: SessionStore::new(Arc::clone(&db), keys),
        identity: Arc::new(AnonymousAdapter),
        recommendations: arxide::recommend::RecommendationService::new(&config.data_dir),
        instance_lock: None,
    };
    (state, db)
}

/// `Cookie` request headers that carry the signed session cookie `signed`.
pub fn session_cookie_headers(signed: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{SESSION_COOKIE_NAME}={signed}"))
            .expect("cookie header value"),
    );
    headers
}

/// One parsed HTTP/1.1 response of the raw test client.
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Response headers in the order they were received.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: String,
}

impl HttpResponse {
    /// Value of `name`, case insensitive.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Send `GET path` to `addr` over a raw HTTP/1.1 connection.
pub async fn http_get(addr: SocketAddr, path: &str) -> HttpResponse {
    let path = path.to_string();
    tokio::task::spawn_blocking(move || blocking_get(addr, &path))
        .await
        .expect("http client task")
}

/// Send a test request over TCP, optionally from a specified loopback source.
pub async fn http_request(
    addr: SocketAddr,
    source: Option<IpAddr>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpResponse {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpSocket;

    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    }
    .expect("client socket");
    if let Some(source) = source {
        socket
            .bind(SocketAddr::new(source, 0))
            .expect("bind client source");
    }
    let mut stream = tokio::time::timeout(Duration::from_secs(5), socket.connect(addr))
        .await
        .expect("client connect timeout")
        .expect("connect client socket");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write HTTP request");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("client response timeout")
        .expect("read HTTP response");
    parse_response(&raw)
}

fn blocking_get(addr: SocketAddr, path: &str) -> HttpResponse {
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .expect("connect to the test server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("write timeout");
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: */*\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .expect("write the request");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the response");
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> HttpResponse {
    let text = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("http response head");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("numeric status code");
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    let chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    });
    HttpResponse {
        status,
        headers,
        body: if chunked {
            dechunk(body)
        } else {
            body.to_string()
        },
    }
}

fn dechunk(body: &str) -> String {
    let mut decoded = String::new();
    let mut rest = body;
    while let Some((size_line, remainder)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
            .unwrap_or(0);
        if size == 0 || remainder.len() < size {
            break;
        }
        decoded.push_str(&remainder[..size]);
        rest = remainder[size..].trim_start_matches("\r\n");
    }
    decoded
}

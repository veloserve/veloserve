//! A cache HIT must not be a weaker response than the MISS for the same URL.
//!
//! VeloServe used to rebuild a hit from the body and content type alone, so
//! every header the application set — `X-Content-Type-Options`, `Cache-Control`,
//! `ETag` — survived the first request and vanished from the next several
//! thousand.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

/// Headers a hit is allowed to differ on: the cache state itself, and the
/// per-connection headers hyper regenerates for every response.
const VOLATILE_HEADERS: &[&str] = &["x-cache", "date", "connection", "content-length"];

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(docroot.path().join("page.html"), "<h1>cached</h1>")
            .context("write page.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;
        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\n\n[php]\nenable = false\n\n[cache]\nenable = true\nl1_enabled = true\nl2_enabled = false\ndefault_ttl = 3600\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            docroot.path().to_string_lossy()
        );
        std::fs::write(&config_path, config_toml).context("write config file")?;

        let child = Command::new(env!("CARGO_BIN_EXE_veloserve"))
            .arg("--config")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start veloserve child process")?;

        wait_until_ready(addr).await?;

        Ok(Self {
            addr,
            _docroot: docroot,
            _config_dir: config_dir,
            child,
        })
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn cache_hit_replays_the_headers_the_miss_sent() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let miss = get_headers(&client, server.addr, "/page.html").await?;
    assert_eq!(miss.cache_state.as_deref(), Some("MISS"));

    let hit = get_headers(&client, server.addr, "/page.html").await?;
    assert_eq!(hit.cache_state.as_deref(), Some("HIT"));

    // The static handler sets these; before the fix none of them survived.
    for name in ["x-content-type-options", "cache-control", "etag", "vary"] {
        assert!(
            miss.headers.contains_key(name),
            "expected the miss to set {name}, got {:?}",
            miss.headers.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            hit.headers.get(name),
            miss.headers.get(name),
            "hit dropped or changed {name}"
        );
    }

    // Nothing else silently disappears either.
    for (name, value) in &miss.headers {
        if VOLATILE_HEADERS.contains(&name.as_str()) {
            continue;
        }
        assert_eq!(
            hit.headers.get(name),
            Some(value),
            "hit dropped or changed {name}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn cache_hit_does_not_duplicate_the_server_identity_headers() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    get_headers(&client, server.addr, "/page.html").await?;
    let hit = get_headers(&client, server.addr, "/page.html").await?;
    assert_eq!(hit.cache_state.as_deref(), Some("HIT"));

    // `cached_response` regenerates these, so replaying a stored copy would
    // emit each of them twice.
    for name in ["server", "x-powered-by", "x-cache", "content-type"] {
        assert_eq!(
            hit.counts.get(name).copied().unwrap_or(0),
            1,
            "expected exactly one {name} on a hit, got {:?}",
            hit.counts.get(name)
        );
    }

    Ok(())
}

struct HeaderResult {
    cache_state: Option<String>,
    headers: HashMap<String, String>,
    counts: HashMap<String, usize>,
}

async fn get_headers(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
) -> Result<HeaderResult> {
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", addr, path))
        .header("Host", "example.test")
        .body(Full::new(Bytes::new()))
        .context("build page request")?;
    let response = client
        .request(request)
        .await
        .context("execute page request")?;
    assert_eq!(response.status(), StatusCode::OK);

    let mut headers = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (name, value) in response.headers() {
        let name = name.as_str().to_string();
        *counts.entry(name.clone()).or_default() += 1;
        if let Ok(value) = value.to_str() {
            headers.insert(name, value.to_string());
        }
    }

    let cache_state = headers.get("x-cache").cloned();
    let _ = response
        .into_body()
        .collect()
        .await
        .context("read page body")?;

    Ok(HeaderResult {
        cache_state,
        headers,
        counts,
    })
}

async fn wait_until_ready(addr: SocketAddr) -> Result<()> {
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);
    let url = format!("http://{}/health", addr);

    for _ in 0..60 {
        let request = Request::builder()
            .method(Method::GET)
            .uri(&url)
            .body(Full::new(Bytes::new()))
            .context("build readiness request")?;

        if let Ok(response) = client.request(request).await {
            if response.status() == StatusCode::OK {
                return Ok(());
            }
        }

        sleep(Duration::from_millis(50)).await;
    }

    Err(anyhow::anyhow!("server did not become ready on {}", addr))
}

fn reserve_local_addr() -> Result<SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind ephemeral socket")?;
    let addr = listener.local_addr().context("read local addr")?;
    drop(listener);
    Ok(addr)
}

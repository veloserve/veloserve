use std::convert::Infallible;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use futures::stream;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

/// The `max_body_size` the test server is started with.
const BODY_LIMIT: usize = 1024;

/// The control API requires a bearer token (#38); these tests exercise it as an
/// authorized caller so the 413 is the only thing standing in the way.
const TEST_API_TOKEN: &str = "body-limit-test-token";

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(
            docroot.path().join("index.html"),
            "<h1>Hello from VeloServe</h1>",
        )
        .context("write index.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;

        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\nmax_body_size = \"1K\"\n\n[api]\ntokens = [\"{}\"]\n\n[php]\nenable = false\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            TEST_API_TOKEN,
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
async fn accepts_bodies_within_the_limit() -> Result<()> {
    let server = TestServer::start().await?;

    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{}/api/v1/wordpress/register", server.addr))
        .header("Host", "example.test")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", TEST_API_TOKEN))
        .body(Full::new(Bytes::from(
            r#"{"site_url":"https://example.test"}"#,
        )))
        .context("build request")?;

    let response = client.request(request).await.context("request failed")?;

    assert_eq!(response.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn rejects_declared_bodies_over_the_limit() -> Result<()> {
    let server = TestServer::start().await?;

    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    // Both the site path and the control API read a request body, and the cap
    // applies to both.
    for path in [
        "/",
        "/api/v1/wordpress/register",
        "/api/v1/cache/invalidate",
    ] {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("http://{}{}", server.addr, path))
            .header("Host", "example.test")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", TEST_API_TOKEN))
            .body(Full::new(Bytes::from(vec![b'x'; BODY_LIMIT * 4])))
            .context("build request")?;

        let response = client
            .request(request)
            .await
            .with_context(|| format!("request failed for {}", path))?;

        assert_eq!(
            response.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "oversized body should be refused on {}",
            path
        );
    }

    Ok(())
}

#[tokio::test]
async fn rejects_chunked_bodies_over_the_limit() -> Result<()> {
    let server = TestServer::start().await?;

    let connector = HttpConnector::new();
    let client: Client<_, BoxBody<Bytes, Infallible>> =
        Client::builder(TokioExecutor::new()).build(connector);

    // No Content-Length to check against, so the cap has to hold while the body
    // streams in.
    let chunks: Vec<std::result::Result<Frame<Bytes>, Infallible>> = (0..8)
        .map(|_| Ok(Frame::data(Bytes::from(vec![b'x'; BODY_LIMIT / 2]))))
        .collect();

    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{}/api/v1/wordpress/register", server.addr))
        .header("Host", "example.test")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", TEST_API_TOKEN))
        .body(StreamBody::new(stream::iter(chunks)).boxed())
        .context("build request")?;

    let response = client.request(request).await.context("request failed")?;

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

async fn wait_until_ready(addr: SocketAddr) -> Result<()> {
    let connector = HttpConnector::new();
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let url = format!("http://{}/health", addr);

    for _ in 0..60 {
        let request = Request::builder()
            .method(Method::GET)
            .uri(&url)
            .body(http_body_util::Empty::<Bytes>::new())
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

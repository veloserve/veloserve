use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;
use tempfile::TempDir;
use tokio::time::sleep;

/// Obviously-fake credential; never a real secret.
const TEST_API_TOKEN: &str = "integration-test-token";

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(docroot.path().join("index.html"), "<h1>Hello</h1>")
            .context("write index.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;

        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\n\n[api]\ntokens = [\"{}\"]\n\n[php]\nenable = false\n\n[cache]\nenable = false\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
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

/// `GET /api/v1/metrics` used to report a hardcoded `0`. It must now report the
/// number of requests the process has actually served, including the metrics
/// request itself, which is counted on the way in.
#[tokio::test]
async fn metrics_reports_the_real_request_count() -> Result<()> {
    let server = TestServer::start().await?;

    let connector = HttpConnector::new();
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let baseline = requests_total(&client, server.addr).await?;
    assert!(
        baseline > 0,
        "readiness probe and the metrics request itself should already be counted, got {}",
        baseline
    );

    const EXTRA_REQUESTS: u64 = 3;
    for _ in 0..EXTRA_REQUESTS {
        let response = get(&client, server.addr, "/").await?;
        assert_eq!(response, StatusCode::OK, "document root should be served");
    }

    // A 404 is still a served request.
    let missing = get(&client, server.addr, "/definitely-not-here.html").await?;
    assert_eq!(missing, StatusCode::NOT_FOUND);

    let after = requests_total(&client, server.addr).await?;

    // `EXTRA_REQUESTS` + the 404 + the second metrics call, which counts itself.
    assert_eq!(
        after,
        baseline + EXTRA_REQUESTS + 2,
        "every served request should be counted exactly once"
    );

    Ok(())
}

async fn requests_total(
    client: &Client<HttpConnector, http_body_util::Empty<Bytes>>,
    addr: SocketAddr,
) -> Result<u64> {
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}/api/v1/metrics", addr))
        .header("authorization", format!("Bearer {}", TEST_API_TOKEN))
        .body(http_body_util::Empty::<Bytes>::new())
        .context("build metrics request")?;

    let response = client
        .request(request)
        .await
        .context("send metrics request")?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "metrics should be served"
    );

    let body = response
        .into_body()
        .collect()
        .await
        .context("read metrics body")?
        .to_bytes();
    let metrics: Value = serde_json::from_slice(&body).context("parse metrics body")?;

    metrics
        .get("requests_total")
        .and_then(Value::as_u64)
        .context("metrics payload should carry a numeric requests_total")
}

async fn get(
    client: &Client<HttpConnector, http_body_util::Empty<Bytes>>,
    addr: SocketAddr,
    path: &str,
) -> Result<StatusCode> {
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", addr, path))
        .body(http_body_util::Empty::<Bytes>::new())
        .context("build request")?;

    let response = client.request(request).await.context("send request")?;
    Ok(response.status())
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

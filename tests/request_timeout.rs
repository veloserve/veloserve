//! `[server] request_timeout`: the bound on how long one request may take to
//! produce a response.
//!
//! Driven over raw TCP rather than a hyper client, because what is under test
//! is a request that never finishes arriving — a client announces a body and
//! then stops sending. A well-behaved client will not produce that, and hyper
//! will not let us build it.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::Bytes;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    /// Start a server with the given `[server] request_timeout` in seconds.
    async fn start(request_timeout: u64) -> Result<Self> {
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
            "[server]\nlisten = \"{}\"\nrequest_timeout = {}\n\n[php]\nenable = false\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            request_timeout,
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

/// A POST that announces a body and then stalls holds the handler inside its
/// body read. Before `request_timeout` was enforced it stayed there forever.
#[tokio::test]
async fn stalled_request_body_is_cut_off_with_504() -> Result<()> {
    let server = TestServer::start(2).await?;

    let addr = server.addr;
    let started = Instant::now();
    let response = tokio::task::spawn_blocking(move || stall_mid_body(addr))
        .await
        .context("join stalled request task")??;
    let elapsed = started.elapsed();

    assert!(
        response.starts_with("HTTP/1.1 504"),
        "expected a 504 for a stalled request body, got: {}",
        response.lines().next().unwrap_or("<nothing>")
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "server took {:?} to time the request out, expected around 2s",
        elapsed
    );

    Ok(())
}

/// The timeout must not touch requests that complete normally.
#[tokio::test]
async fn a_normal_request_is_unaffected() -> Result<()> {
    let server = TestServer::start(2).await?;

    let connector = HttpConnector::new();
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}/", server.addr))
        .header("Host", "example.test")
        .body(http_body_util::Empty::<Bytes>::new())
        .context("build request")?;

    let response = client.request(request).await.context("request failed")?;
    assert_eq!(response.status(), StatusCode::OK);

    Ok(())
}

/// Send a request head announcing a 1024-byte body, send a few bytes of it,
/// then stop and wait for whatever the server does. Returns the raw response.
fn stall_mid_body(addr: SocketAddr) -> Result<String> {
    let mut stream = TcpStream::connect(addr).context("connect to server")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .context("set read timeout")?;

    let head = "POST /upload HTTP/1.1\r\n\
         Host: example.test\r\n\
         Content-Length: 1024\r\n\
         Content-Type: application/octet-stream\r\n\
         \r\n";
    stream.write_all(head.as_bytes()).context("write head")?;
    stream.write_all(b"partial").context("write partial body")?;
    stream.flush().context("flush")?;

    // The remaining 1017 bytes never arrive.
    let mut response = Vec::new();
    // Reads until the server responds and closes, or the read timeout fires.
    let _ = stream.read_to_end(&mut response);

    Ok(String::from_utf8_lossy(&response).into_owned())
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

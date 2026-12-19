//! End-to-end tests for `[php] mode = "socket"`: VeloServe talking to a real
//! vephp worker over its Unix socket.
//!
//! Neither side needs a real PHP. vephp runs a fake php-cgi that echoes the
//! CGI environment and request body back, and VeloServe's own `binary_path`
//! points at a different fake that prints `VIA-CGI`. Socket mode used to check
//! that the socket existed and then run php-cgi itself (#73); if that ever
//! comes back, `VIA-CGI` shows up in a response and these tests fail.
#![cfg(unix)]

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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

mod common;
use common::reserve_local_addr;

/// php-cgi stand-in for vephp: CGI headers, then what it was given.
const VEPHP_FAKE_PHP: &str = r#"#!/bin/sh
printf 'Content-Type: text/plain\r\nX-Frame-Options: SAMEORIGIN\r\n\r\n'
printf 'VIA-VEPHP\n'
printf 'script=%s\n' "$SCRIPT_FILENAME"
printf 'method=%s\n' "$REQUEST_METHOD"
printf 'remote=%s\n' "$REMOTE_ADDR"
printf 'body='
cat
"#;

/// php-cgi stand-in for VeloServe itself; must never run in socket mode.
const CGI_FALLBACK_FAKE_PHP: &str = r#"#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\nVIA-CGI\n'
"#;

struct Stack {
    addr: SocketAddr,
    docroot: TempDir,
    socket_path: PathBuf,
    _work: TempDir,
    veloserve: Child,
    vephp: Option<Child>,
}

impl Stack {
    async fn start() -> Result<Self> {
        let work = tempfile::tempdir().context("create work dir")?;
        let docroot = tempfile::tempdir().context("create docroot")?;
        std::fs::write(docroot.path().join("index.php"), "<?php echo 'unused';")
            .context("write index.php")?;

        let vephp_php = write_executable(work.path(), "vephp-php-cgi", VEPHP_FAKE_PHP)?;
        let cgi_php = write_executable(work.path(), "cgi-php-cgi", CGI_FALLBACK_FAKE_PHP)?;
        let socket_path = work.path().join("vephp.sock");

        let vephp = Command::new(env!("CARGO_BIN_EXE_vephp"))
            .arg("-s")
            .arg(&socket_path)
            .arg("--docroot")
            .arg(docroot.path())
            .arg("--php")
            .arg(&vephp_php)
            .arg("-w")
            .arg("4")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start vephp")?;

        for _ in 0..100 {
            if socket_path.exists() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        anyhow::ensure!(socket_path.exists(), "vephp did not create its socket");

        let addr = reserve_local_addr()?;
        let config_path = work.path().join("veloserve.toml");
        std::fs::write(
            &config_path,
            format!(
                "[server]\nlisten = \"{}\"\n\n[php]\nenable = true\nmode = \"socket\"\nsocket_path = \"{}\"\nbinary_path = \"{}\"\nmax_execution_time = 10\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.php\"]\n",
                addr,
                socket_path.display(),
                cgi_php.display(),
                docroot.path().display()
            ),
        )
        .context("write config")?;

        let veloserve = Command::new(env!("CARGO_BIN_EXE_veloserve"))
            .arg("--config")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start veloserve")?;

        let stack = Self {
            addr,
            docroot,
            socket_path,
            _work: work,
            veloserve,
            vephp: Some(vephp),
        };
        wait_until_ready(stack.addr).await?;
        Ok(stack)
    }

    fn stop_vephp(&mut self) {
        if let Some(mut vephp) = self.vephp.take() {
            let _ = vephp.kill();
            let _ = vephp.wait();
        }
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.veloserve.kill();
        let _ = self.veloserve.wait();
        self.stop_vephp();
    }
}

#[tokio::test]
async fn php_requests_are_executed_by_vephp() -> Result<()> {
    let stack = Stack::start().await?;

    let (status, headers, body) = send(stack.addr, Method::GET, "/index.php", "").await?;

    assert_eq!(status, StatusCode::OK, "body: {}", body);
    assert!(
        body.contains("VIA-VEPHP"),
        "request was not run by vephp: {}",
        body
    );
    assert!(
        !body.contains("VIA-CGI"),
        "socket mode fell back to php-cgi: {}",
        body
    );
    assert_eq!(
        headers.get("x-frame-options").map(|v| v.as_bytes()),
        Some(&b"SAMEORIGIN"[..]),
        "CGI headers from vephp's php-cgi must reach the client"
    );

    // vephp pins SCRIPT_FILENAME to the canonical, sandbox-checked path.
    let canonical = stack.docroot.path().canonicalize()?.join("index.php");
    assert!(
        body.contains(&format!("script={}", canonical.display())),
        "unexpected SCRIPT_FILENAME: {}",
        body
    );
    assert!(body.contains("method=GET"), "body: {}", body);
    assert!(body.contains("remote=127.0.0.1"), "body: {}", body);

    Ok(())
}

#[tokio::test]
async fn post_bodies_reach_php_through_vephp() -> Result<()> {
    let stack = Stack::start().await?;

    let (status, _, body) =
        send(stack.addr, Method::POST, "/index.php", "user=alice&note=hi").await?;

    assert_eq!(status, StatusCode::OK, "body: {}", body);
    assert!(body.contains("method=POST"), "body: {}", body);
    assert!(
        body.contains("body=user=alice&note=hi"),
        "POST body did not reach php-cgi's stdin: {}",
        body
    );

    Ok(())
}

/// Uploads and downloads over 8 MB used to fail in socket mode.
#[tokio::test]
async fn large_bodies_pass_through_vephp_in_both_directions() -> Result<()> {
    let stack = Stack::start().await?;
    let upload = "0123456789abcdef".repeat(20 * 1024 * 1024 / 16);

    let (status, _, body) = send(stack.addr, Method::POST, "/index.php", &upload).await?;

    assert_eq!(status, StatusCode::OK);
    let (_, echoed) = body.split_once("body=").context("no body in response")?;
    // Not assert_eq: a failure would print 40 MB.
    assert!(echoed == upload, "{} bytes came back", echoed.len());

    Ok(())
}

#[tokio::test]
async fn concurrent_requests_all_succeed() -> Result<()> {
    let stack = Stack::start().await?;

    let requests = (0..8).map(|i| {
        let addr = stack.addr;
        tokio::spawn(
            async move { send(addr, Method::POST, "/index.php", &format!("n={}", i)).await },
        )
    });

    for (i, handle) in requests.enumerate() {
        let (status, _, body) = handle.await??;
        // Twice as many requests as worker slots: the overflow waits for a
        // slot rather than being refused, and nothing gets mixed up.
        assert_eq!(status, StatusCode::OK, "request {}: {}", i, body);
        assert!(body.contains(&format!("body=n={}", i)), "body: {}", body);
    }

    Ok(())
}

#[tokio::test]
async fn a_stopped_worker_is_an_error_not_a_php_cgi_fallback() -> Result<()> {
    let mut stack = Stack::start().await?;
    stack.stop_vephp();
    let _ = std::fs::remove_file(&stack.socket_path);

    let (status, _, body) = send(stack.addr, Method::GET, "/index.php", "").await?;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {}", body);
    assert!(
        !body.contains("VIA-CGI"),
        "socket mode fell back to php-cgi when vephp was down: {}",
        body
    );

    Ok(())
}

fn write_executable(dir: &Path, name: &str, contents: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, contents).with_context(|| format!("write {}", name))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", name))?;
    Ok(path)
}

async fn send(
    addr: SocketAddr,
    method: Method,
    uri: &str,
    body: &str,
) -> Result<(StatusCode, hyper::HeaderMap, String)> {
    let client: Client<_, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build(HttpConnector::new());

    let request = Request::builder()
        .method(method)
        .uri(format!("http://{}{}", addr, uri))
        .header("Host", "example.test")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(Full::new(Bytes::from(body.to_string())))
        .context("build request")?;

    let response = client.request(request).await.context("send request")?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await?.to_bytes();
    Ok((status, headers, String::from_utf8_lossy(&body).into_owned()))
}

async fn wait_until_ready(addr: SocketAddr) -> Result<()> {
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(HttpConnector::new());

    for _ in 0..100 {
        let request = Request::builder()
            .uri(format!("http://{}/health", addr))
            .body(http_body_util::Empty::<Bytes>::new())
            .context("build readiness request")?;
        if let Ok(response) = client.request(request).await {
            if response.status() == StatusCode::OK {
                return Ok(());
            }
        }
        sleep(Duration::from_millis(50)).await;
    }

    Err(anyhow::anyhow!(
        "veloserve did not become ready on {}",
        addr
    ))
}

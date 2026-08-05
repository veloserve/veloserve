//! End-to-end coverage for the `/api/v1/*` control-API credential.
//!
//! The control API shares the public listener with customer sites, so these
//! tests drive a real server process the way an anonymous internet caller
//! would.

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

/// Obviously-fake credential; never a real secret.
const TEST_API_TOKEN: &str = "integration-test-token";

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    /// Start a server with the given tokens in `[api] tokens`
    async fn start(api_tokens: &[&str]) -> Result<Self> {
        Self::start_with_env(api_tokens, None).await
    }

    /// Start a server with config-file tokens and an optional `VELOSERVE_API_TOKEN`
    async fn start_with_env(api_tokens: &[&str], env_token: Option<&str>) -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(docroot.path().join("index.html"), "<h1>Hello</h1>")
            .context("write index.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;
        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let api_block = if api_tokens.is_empty() {
            String::new()
        } else {
            let list = api_tokens
                .iter()
                .map(|token| format!("\"{}\"", token))
                .collect::<Vec<_>>()
                .join(", ");
            format!("[api]\ntokens = [{}]\n\n", list)
        };
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\n\n{}[php]\nenable = false\n\n[cache]\nenable = true\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            api_block,
            docroot.path().to_string_lossy()
        );
        std::fs::write(&config_path, config_toml).context("write config file")?;

        let mut command = Command::new(env!("CARGO_BIN_EXE_veloserve"));
        command.arg("--config").arg(&config_path);
        match env_token {
            Some(token) => {
                command.env("VELOSERVE_API_TOKEN", token);
            }
            // A developer's own exported token would be accepted too, and would
            // turn the "no token configured" cases green for the wrong reason.
            None => {
                command.env_remove("VELOSERVE_API_TOKEN");
            }
        }

        let child = command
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
async fn control_api_is_refused_when_no_token_is_configured() -> Result<()> {
    let server = TestServer::start(&[]).await?;
    let client = http_client();

    // The destructive no-argument purge is the one that drops every tenant's
    // cache, so it must fail closed rather than default to "purge all".
    for (method, path) in [
        (Method::GET, "/api/v1/status"),
        (Method::GET, "/api/v1/cache/config"),
        (Method::GET, "/api/v1/cache/stats"),
        (Method::POST, "/api/v1/cache/purge"),
        (Method::POST, "/api/v1/cache/warm"),
        (Method::POST, "/api/v1/wordpress/register"),
    ] {
        let status = request(&client, server.addr, method.clone(), path, None).await?;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{} {} should be refused with no token configured",
            method,
            path
        );
    }

    Ok(())
}

#[tokio::test]
async fn control_api_rejects_missing_and_wrong_tokens() -> Result<()> {
    let server = TestServer::start(&[TEST_API_TOKEN]).await?;
    let client = http_client();

    let anonymous = request(
        &client,
        server.addr,
        Method::POST,
        "/api/v1/cache/purge",
        None,
    )
    .await?;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    for wrong in [
        "Bearer wrong-token",
        // A correct prefix must not be accepted.
        "Bearer integration-test-toke",
        "Bearer ",
        &format!("Basic {}", TEST_API_TOKEN),
        TEST_API_TOKEN,
    ] {
        let status = request(
            &client,
            server.addr,
            Method::POST,
            "/api/v1/cache/purge",
            Some(wrong),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "credential {:?} should be rejected",
            wrong
        );
    }

    Ok(())
}

#[tokio::test]
async fn control_api_accepts_the_configured_bearer_token() -> Result<()> {
    let server = TestServer::start(&[TEST_API_TOKEN]).await?;
    let client = http_client();
    let authorization = format!("Bearer {}", TEST_API_TOKEN);

    for (method, path) in [
        (Method::GET, "/api/v1/status"),
        (Method::GET, "/api/v1/cache/stats"),
        (Method::GET, "/api/v1/cache/config"),
        (Method::POST, "/api/v1/cache/purge"),
    ] {
        let status = request(
            &client,
            server.addr,
            method.clone(),
            path,
            Some(&authorization),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "{} {} should be served",
            method,
            path
        );
    }

    // Casing of the scheme is the client's choice, not a credential.
    let lowercase = request(
        &client,
        server.addr,
        Method::GET,
        "/api/v1/status",
        Some(&format!("bearer {}", TEST_API_TOKEN)),
    )
    .await?;
    assert_eq!(lowercase, StatusCode::OK);

    Ok(())
}

#[tokio::test]
async fn every_token_in_the_list_is_accepted() -> Result<()> {
    // WHM issues one token per integration, so revoking the WordPress plugin's
    // token must not invalidate the others.
    let second = "integration-test-token-two";
    let server = TestServer::start(&[TEST_API_TOKEN, second]).await?;
    let client = http_client();

    for token in [TEST_API_TOKEN, second] {
        let status = request(
            &client,
            server.addr,
            Method::GET,
            "/api/v1/status",
            Some(&format!("Bearer {}", token)),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "token {:?} should be accepted",
            token
        );
    }

    let unknown = request(
        &client,
        server.addr,
        Method::GET,
        "/api/v1/status",
        Some("Bearer integration-test-token-three"),
    )
    .await?;
    assert_eq!(unknown, StatusCode::UNAUTHORIZED);

    Ok(())
}

#[tokio::test]
async fn env_token_enables_the_api_without_a_config_block() -> Result<()> {
    // The standalone path: no [api] block on disk, secret supplied by the
    // service manager's environment.
    let env_token = "integration-test-env-token";
    let server = TestServer::start_with_env(&[], Some(env_token)).await?;
    let client = http_client();

    let authorized = request(
        &client,
        server.addr,
        Method::GET,
        "/api/v1/status",
        Some(&format!("Bearer {}", env_token)),
    )
    .await?;
    assert_eq!(authorized, StatusCode::OK);

    let anonymous = request(&client, server.addr, Method::GET, "/api/v1/status", None).await?;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    Ok(())
}

#[tokio::test]
async fn env_token_is_accepted_alongside_config_tokens() -> Result<()> {
    let env_token = "integration-test-env-token";
    let server = TestServer::start_with_env(&[TEST_API_TOKEN], Some(env_token)).await?;
    let client = http_client();

    for token in [TEST_API_TOKEN, env_token] {
        let status = request(
            &client,
            server.addr,
            Method::GET,
            "/api/v1/status",
            Some(&format!("Bearer {}", token)),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "token {:?} should be accepted",
            token
        );
    }

    Ok(())
}

#[tokio::test]
async fn health_and_site_content_stay_public() -> Result<()> {
    let server = TestServer::start(&[TEST_API_TOKEN]).await?;
    let client = http_client();

    // Load balancers probe /health without credentials, and gating the control
    // API must not gate the sites the server exists to serve.
    for path in ["/health", "/healthz", "/index.html", "/"] {
        let status = request(&client, server.addr, Method::GET, path, None).await?;
        assert_eq!(status, StatusCode::OK, "{} should stay public", path);
    }

    Ok(())
}

fn http_client() -> Client<HttpConnector, Full<Bytes>> {
    Client::builder(TokioExecutor::new()).build(HttpConnector::new())
}

async fn request(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    method: Method,
    path: &str,
    authorization: Option<&str>,
) -> Result<StatusCode> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://{}{}", addr, path))
        .header("Host", "example.test")
        .header("Content-Type", "application/json");
    if let Some(value) = authorization {
        builder = builder.header("Authorization", value);
    }

    let request = builder
        .body(Full::new(Bytes::from("{}")))
        .context("build request")?;
    let response = client.request(request).await.context("execute request")?;
    let status = response.status();
    let _ = response.into_body().collect().await.context("read body")?;
    Ok(status)
}

fn reserve_local_addr() -> Result<SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind ephemeral port")?;
    let addr = listener.local_addr().context("read local addr")?;
    drop(listener);
    Ok(addr)
}

async fn wait_until_ready(addr: SocketAddr) -> Result<()> {
    for _ in 0..100 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("server did not become ready on {}", addr)
}

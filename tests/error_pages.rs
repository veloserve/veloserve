use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

/// Header VeloServe uses internally to mark its own error responses. It must
/// never reach a client.
const INTERNAL_ERROR_MARKER: &str = "x-veloserve-internal-error";

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        let root = docroot.path();

        std::fs::write(root.join("index.html"), "<h1>Hello from VeloServe</h1>")
            .context("write index.html")?;
        std::fs::write(root.join("page.php"), "<?php echo 'php source secret'; ?>")
            .context("write page.php")?;
        std::fs::create_dir(root.join("no-index")).context("create no-index dir")?;

        let errors = root.join("errors");
        std::fs::create_dir(&errors).context("create errors dir")?;
        std::fs::write(errors.join("404.html"), "<h1>custom not found</h1>")
            .context("write 404.html")?;
        std::fs::write(errors.join("403.txt"), "custom forbidden").context("write 403.txt")?;
        std::fs::write(errors.join("500.php"), "<?php echo 'php source secret'; ?>")
            .context("write 500.php")?;

        let addr = reserve_local_addr().context("reserve local port")?;

        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let root = root.to_string_lossy();
        let config_toml = format!(
            r#"
[server]
listen = "{addr}"

[php]
enable = false

[[virtualhost]]
domain = "custom.test"
root = "{root}"
index = ["index.html"]
error_pages = {{ 404 = "/errors/404.html", 403 = "/errors/403.txt" }}

[[virtualhost]]
domain = "broken.test"
root = "{root}"
index = ["index.html"]
error_pages = {{ 404 = "/errors/does-not-exist.html", 500 = "/errors/500.php", 403 = "/../../etc/passwd" }}

[[virtualhost]]
domain = "*"
root = "{root}"
index = ["index.html"]
"#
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
async fn configured_error_pages_replace_the_built_in_bodies() -> Result<()> {
    let server = TestServer::start().await?;

    let (status, headers, body) = get(&server, "custom.test", "/missing-page").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, "<h1>custom not found</h1>");
    assert_eq!(
        headers
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );

    // The content type follows the error page itself, not the built-in body.
    let (status, headers, body) = get(&server, "custom.test", "/no-index/").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "custom forbidden");
    assert_eq!(
        headers
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );

    Ok(())
}

#[tokio::test]
async fn a_vhost_without_error_pages_keeps_the_built_in_bodies() -> Result<()> {
    let server = TestServer::start().await?;

    let (status, _, body) = get(&server, "other.test", "/missing-page").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body.contains("404 Not Found"),
        "expected the built-in 404 body, got: {body}"
    );

    Ok(())
}

#[tokio::test]
async fn an_unusable_error_page_falls_back_to_the_built_in_body() -> Result<()> {
    let server = TestServer::start().await?;

    // Configured file does not exist.
    let (status, _, body) = get(&server, "broken.test", "/missing-page").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body.contains("404 Not Found"),
        "expected the built-in 404 body, got: {body}"
    );

    // A PHP error page is refused rather than served as source.
    let (status, _, body) = get(&server, "broken.test", "/page.php").await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        !body.contains("php source secret"),
        "PHP error page source leaked into the response"
    );
    assert!(
        body.contains("500 Internal Server Error"),
        "expected the built-in 500 body, got: {body}"
    );

    // `..` in a configured page cannot escape the document root.
    let (status, _, body) = get(&server, "broken.test", "/no-index/").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !body.contains("root:"),
        "error page path escaped the document root"
    );

    Ok(())
}

#[tokio::test]
async fn the_internal_error_marker_never_reaches_a_client() -> Result<()> {
    let server = TestServer::start().await?;

    for (host, path) in [
        ("custom.test", "/missing-page"),
        ("custom.test", "/no-index/"),
        ("broken.test", "/page.php"),
        ("other.test", "/missing-page"),
        ("other.test", "/api/v1/not-a-real-endpoint"),
    ] {
        let (_, headers, _) = get(&server, host, path).await?;
        assert!(
            !headers.contains_key(INTERNAL_ERROR_MARKER),
            "{INTERNAL_ERROR_MARKER} leaked on {host}{path}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn successful_responses_are_untouched() -> Result<()> {
    let server = TestServer::start().await?;

    let (status, _, body) = get(&server, "custom.test", "/").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "<h1>Hello from VeloServe</h1>");

    Ok(())
}

async fn get(
    server: &TestServer,
    host: &str,
    path: &str,
) -> Result<(StatusCode, hyper::HeaderMap, String)> {
    let connector = HttpConnector::new();
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", server.addr, path))
        .header("Host", host)
        .body(http_body_util::Empty::<Bytes>::new())
        .context("build request")?;

    let response: Response<_> = client
        .request(request)
        .await
        .with_context(|| format!("request failed for {host}{path}"))?;

    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .context("read response body")?
        .to_bytes();

    Ok((status, headers, String::from_utf8_lossy(&body).to_string()))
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

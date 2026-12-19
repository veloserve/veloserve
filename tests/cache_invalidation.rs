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
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::time::sleep;

mod common;
use common::reserve_local_addr;

/// Obviously-fake credential for the gated `/api/v1/*` control API.
const TEST_API_TOKEN: &str = "integration-test-token";

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        Self::start_with_vary(&[]).await
    }

    /// Start a server whose single vhost varies its cache on `vary` headers.
    async fn start_with_vary(vary: &[&str]) -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::create_dir_all(docroot.path().join("catalog")).context("create catalog dir")?;
        std::fs::write(docroot.path().join("catalog").join("a.html"), "<h1>A</h1>")
            .context("write a.html")?;
        std::fs::write(docroot.path().join("catalog").join("b.html"), "<h1>B</h1>")
            .context("write b.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;
        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let vhost_cache = if vary.is_empty() {
            String::new()
        } else {
            let list = vary
                .iter()
                .map(|name| format!("\"{}\"", name))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "\n[virtualhost.cache]\nenable = true\nttl = 3600\nvary = [{}]\n",
                list
            )
        };
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\n\n[api]\ntokens = [\"{}\"]\n\n[php]\nenable = false\n\n[cache]\nenable = true\nl1_enabled = true\nl2_enabled = false\ndefault_ttl = 3600\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n{}",
            addr,
            TEST_API_TOKEN,
            docroot.path().to_string_lossy(),
            vhost_cache
        );
        std::fs::write(&config_path, config_toml).context("write config file")?;

        let child = Command::new(env!("CARGO_BIN_EXE_veloserve"))
            .arg("--config")
            .arg(&config_path)
            // A developer's own exported token would be accepted alongside the
            // one above; drop it so the test exercises exactly what it configures.
            .env_remove("VELOSERVE_API_TOKEN")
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
async fn magento_style_invalidation_contract_works() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    warm_path(&client, server.addr, "/catalog/a.html").await?;
    warm_path(&client, server.addr, "/catalog/b.html").await?;

    let invalidate_url = json!({
        "scope": "url",
        "domain": "example.test",
        "paths": ["/catalog/a.html"]
    });
    let response = post_json(
        &client,
        server.addr,
        "/api/v1/cache/invalidate",
        &invalidate_url,
        &[],
    )
    .await?;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["scope"], "url");
    assert_eq!(response.body["deduped"], false);
    assert!(response.body["affected_keys"].as_u64().unwrap_or(0) >= 1);

    let a_after_url = get_path(&client, server.addr, "/catalog/a.html").await?;
    assert_eq!(a_after_url.status, StatusCode::OK);
    assert_eq!(a_after_url.cache_header.as_deref(), Some("MISS"));

    let b_after_url = get_path(&client, server.addr, "/catalog/b.html").await?;
    assert_eq!(b_after_url.status, StatusCode::OK);
    assert_eq!(b_after_url.cache_header.as_deref(), Some("HIT"));

    let invalidate_tag = json!({
        "scope": "tag",
        "tags": ["path:example.test/catalog/b.html"]
    });
    let response = post_json(
        &client,
        server.addr,
        "/api/v1/cache/invalidate",
        &invalidate_tag,
        &[],
    )
    .await?;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["scope"], "tag");
    assert!(response.body["affected_keys"].as_u64().unwrap_or(0) >= 1);

    let b_after_tag = get_path(&client, server.addr, "/catalog/b.html").await?;
    assert_eq!(b_after_tag.cache_header.as_deref(), Some("MISS"));

    warm_path(&client, server.addr, "/catalog/a.html").await?;
    warm_path(&client, server.addr, "/catalog/b.html").await?;

    let invalidate_group = json!({
        "scope": "tag_group",
        "groups": [{
            "name": "catalog",
            "tags": [
                "path:example.test/catalog/a.html",
                "path:example.test/catalog/b.html"
            ]
        }]
    });
    let response = post_json(
        &client,
        server.addr,
        "/api/v1/cache/invalidate",
        &invalidate_group,
        &[("x-idempotency-key", "magento-group-1")],
    )
    .await?;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["scope"], "tag_group");

    let response_deduped = post_json(
        &client,
        server.addr,
        "/api/v1/cache/invalidate",
        &invalidate_group,
        &[("x-idempotency-key", "magento-group-1")],
    )
    .await?;
    assert_eq!(response_deduped.status, StatusCode::ACCEPTED);
    assert_eq!(response_deduped.body["deduped"], true);

    let a_after_group = get_path(&client, server.addr, "/catalog/a.html").await?;
    let b_after_group = get_path(&client, server.addr, "/catalog/b.html").await?;
    assert_eq!(a_after_group.cache_header.as_deref(), Some("MISS"));
    assert_eq!(b_after_group.cache_header.as_deref(), Some("MISS"));

    Ok(())
}

/// Purge and stats used to print a result without contacting the server.
#[tokio::test]
async fn cache_commands_reach_the_running_server() -> Result<()> {
    let server = TestServer::start().await?;
    let client: Client<_, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build(HttpConnector::new());
    let api = format!("http://{}", server.addr);
    let cache = |args: &[&str], token: &str| {
        Command::new(env!("CARGO_BIN_EXE_veloserve"))
            .arg("cache")
            .args(args)
            .args(["--api", &api])
            .env("VELOSERVE_API_TOKEN", token)
            .output()
    };
    let path = "/catalog/a.html";

    for purge in [
        &["purge", "--all"][..],
        &["purge", "--domain", "example.test"],
        &["purge", "--tag", "domain:example.test"],
    ] {
        warm_path(&client, server.addr, path).await?;
        let output = cache(purge, TEST_API_TOKEN)?;
        assert!(output.status.success(), "{purge:?}: {output:?}");
        let page = get_path(&client, server.addr, path).await?;
        assert_eq!(page.cache_header.as_deref(), Some("MISS"), "{purge:?}");
    }

    let output = cache(&["stats"], TEST_API_TOKEN)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("Entries:      1 in memory"), "{stdout}");

    // Another domain, a refused token and a missing target leave the page alone.
    assert!(cache(&["purge", "--domain", "other.test"], TEST_API_TOKEN)?
        .status
        .success());
    let refused = cache(&["purge", "--all"], "wrong")?;
    assert!(!refused.status.success(), "{refused:?}");
    assert!(!String::from_utf8_lossy(&refused.stdout).contains("Purged"));
    assert!(!cache(&["purge"], TEST_API_TOKEN)?.status.success());
    let page = get_path(&client, server.addr, path).await?;
    assert_eq!(page.cache_header.as_deref(), Some("HIT"));

    drop(server);
    assert!(!cache(&["purge", "--all"], TEST_API_TOKEN)?.status.success());
    assert!(!cache(&["stats"], TEST_API_TOKEN)?.status.success());
    Ok(())
}

#[tokio::test]
async fn an_unclear_purge_is_refused_and_purges_nothing() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);
    let purge = |query: &str| format!("/api/v1/cache/purge{}", query);

    warm_path(&client, server.addr, "/catalog/a.html").await?;
    warm_path(&client, server.addr, "/catalog/b.html").await?;

    for query in [
        "?path=/catalog/a.html",
        "?domain=",
        "?domain",
        "?domian=example.test",
        "?domain=example.test&tag=shop",
        "?domain=example.test&domain=other.test",
    ] {
        let response = get_json(&client, server.addr, &purge(query)).await?;
        assert_eq!(response.status, StatusCode::BAD_REQUEST, "{}", query);
        assert_eq!(response.body["success"], false, "{}", query);
        for page in ["/catalog/a.html", "/catalog/b.html"] {
            let page = get_path(&client, server.addr, page).await?;
            assert_eq!(page.cache_header.as_deref(), Some("HIT"), "{}", query);
        }
    }

    // With the domain, only that page goes.
    let query = purge("?domain=example.test&path=/catalog/a.html");
    let response = get_json(&client, server.addr, &query).await?;
    assert_eq!(response.status, StatusCode::OK);
    let a = get_path(&client, server.addr, "/catalog/a.html").await?;
    let b = get_path(&client, server.addr, "/catalog/b.html").await?;
    assert_eq!(a.cache_header.as_deref(), Some("MISS"));
    assert_eq!(b.cache_header.as_deref(), Some("HIT"));

    // Without parameters, everything does.
    let response = get_json(&client, server.addr, &purge("")).await?;
    assert_eq!(response.status, StatusCode::OK);
    let b = get_path(&client, server.addr, "/catalog/b.html").await?;
    assert_eq!(b.cache_header.as_deref(), Some("MISS"));

    Ok(())
}

#[tokio::test]
async fn cache_warm_endpoint_processes_queue_and_populates_cache() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let warm_payload = json!({
        "urls": ["/catalog/a.html"],
        "domain": "example.test",
        "trigger": "manual"
    });
    let warm_response = post_json(
        &client,
        server.addr,
        "/api/v1/cache/warm",
        &warm_payload,
        &[],
    )
    .await?;
    assert_eq!(warm_response.status, StatusCode::OK);
    assert!(
        warm_response.body["outcome"]["queued"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    let mut warmed = false;
    for _ in 0..30 {
        let stats = get_json(&client, server.addr, "/api/v1/cache/stats").await?;
        let processed = stats.body["warming"]["processed_total"]
            .as_u64()
            .unwrap_or(0);
        let success = stats.body["warming"]["success_total"].as_u64().unwrap_or(0);
        if processed >= 1 && success >= 1 {
            warmed = true;
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert!(warmed, "cache warm queue did not process target in time");

    let page = get_path(&client, server.addr, "/catalog/a.html").await?;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.cache_header.as_deref(), Some("HIT"));

    Ok(())
}

#[tokio::test]
async fn configured_vary_header_separates_cache_variants() -> Result<()> {
    let server = TestServer::start_with_vary(&["Accept-Encoding"]).await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let path = "/catalog/a.html";
    let gzip = [("Accept-Encoding", "gzip")];

    let first = get_path_with_headers(&client, server.addr, path, &gzip).await?;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.cache_header.as_deref(), Some("MISS"));

    let second = get_path_with_headers(&client, server.addr, path, &gzip).await?;
    assert_eq!(second.cache_header.as_deref(), Some("HIT"));

    // A different encoding must not be served the entry stored for gzip.
    let other =
        get_path_with_headers(&client, server.addr, path, &[("Accept-Encoding", "br")]).await?;
    assert_eq!(other.cache_header.as_deref(), Some("MISS"));

    // ...and storing it must not have displaced the gzip variant.
    let again = get_path_with_headers(&client, server.addr, path, &gzip).await?;
    assert_eq!(again.cache_header.as_deref(), Some("HIT"));

    // An absent header is its own variant, not a match for any present value.
    let absent = get_path(&client, server.addr, path).await?;
    assert_eq!(absent.cache_header.as_deref(), Some("MISS"));

    Ok(())
}

#[tokio::test]
async fn vary_values_are_normalized_before_keying() -> Result<()> {
    let server = TestServer::start_with_vary(&["Accept-Encoding"]).await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let path = "/catalog/b.html";

    let first = get_path_with_headers(
        &client,
        server.addr,
        path,
        &[("Accept-Encoding", "gzip, deflate")],
    )
    .await?;
    assert_eq!(first.cache_header.as_deref(), Some("MISS"));

    // Same set, different order, casing and spacing — one variant, not three.
    for value in ["deflate, gzip", "DEFLATE,GZIP", " gzip ,deflate "] {
        let hit = get_path_with_headers(&client, server.addr, path, &[("Accept-Encoding", value)])
            .await?;
        assert_eq!(
            hit.cache_header.as_deref(),
            Some("HIT"),
            "Accept-Encoding {:?} should reuse the gzip+deflate entry",
            value
        );
    }

    Ok(())
}

#[tokio::test]
async fn vhost_without_vary_keeps_a_single_entry() -> Result<()> {
    let server = TestServer::start().await?;
    let connector = HttpConnector::new();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);

    let path = "/catalog/a.html";

    let first =
        get_path_with_headers(&client, server.addr, path, &[("Accept-Encoding", "gzip")]).await?;
    assert_eq!(first.cache_header.as_deref(), Some("MISS"));

    let second =
        get_path_with_headers(&client, server.addr, path, &[("Accept-Encoding", "br")]).await?;
    assert_eq!(
        second.cache_header.as_deref(),
        Some("HIT"),
        "an unconfigured vary header must not split the cache"
    );

    Ok(())
}

struct HttpResult {
    status: StatusCode,
    body: Value,
}

struct PageResult {
    status: StatusCode,
    cache_header: Option<String>,
}

async fn post_json(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
    payload: &Value,
    headers: &[(&str, &str)],
) -> Result<HttpResult> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{}{}", addr, path))
        .header("Host", "example.test")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", TEST_API_TOKEN))
        .header("x-veloserve-request-id", "test-request");

    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }

    let request = builder
        .body(Full::new(Bytes::from(payload.to_string())))
        .context("build json request")?;
    let response = client
        .request(request)
        .await
        .context("execute json request")?;
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .context("read json response body")?
        .to_bytes();
    let body = serde_json::from_slice(&body).context("parse json response")?;
    Ok(HttpResult { status, body })
}

async fn get_path(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
) -> Result<PageResult> {
    get_path_with_headers(client, addr, path, &[]).await
}

async fn get_path_with_headers(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<PageResult> {
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", addr, path))
        .header("Host", "example.test");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .body(Full::new(Bytes::new()))
        .context("build page request")?;
    let response = client
        .request(request)
        .await
        .context("execute page request")?;
    let status = response.status();
    let cache_header = response
        .headers()
        .get("X-Cache")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let _ = response
        .into_body()
        .collect()
        .await
        .context("read page body")?;
    Ok(PageResult {
        status,
        cache_header,
    })
}

async fn get_json(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
) -> Result<HttpResult> {
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", addr, path))
        .header("Host", "example.test")
        .header("Authorization", format!("Bearer {}", TEST_API_TOKEN))
        .body(Full::new(Bytes::new()))
        .context("build json GET request")?;
    let response = client
        .request(request)
        .await
        .context("execute json GET request")?;
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .context("read json GET body")?
        .to_bytes();
    let body = serde_json::from_slice(&body).context("parse json GET response")?;
    Ok(HttpResult { status, body })
}

async fn warm_path(
    client: &Client<HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
) -> Result<()> {
    let first = get_path(client, addr, path).await?;
    assert_eq!(first.status, StatusCode::OK);
    let second = get_path(client, addr, path).await?;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.cache_header.as_deref(), Some("HIT"));
    Ok(())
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

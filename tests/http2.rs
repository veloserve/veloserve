//! HTTP/2 over TLS, end to end: ALPN, virtual host routing, the PHP
//! environment, and connection slots.

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::http2::SendRequest;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::ServerName;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

const IDLE_TIMEOUT: Duration = Duration::from_secs(2);
const PATIENCE: Duration = Duration::from_secs(20);

/// Larger than hyper's client-side HTTP/2 windows, so a client that stops
/// reading leaves most of it on the server.
const BIG_FILE_SIZE: usize = 16 * 1024 * 1024;

/// Stands in for php-cgi and reports what the server passed to it.
const FAKE_PHP: &str = r#"#!/bin/sh
cat > /dev/null
printf 'Content-Type: text/html\r\n\r\n'
printf 'host=%s\nuri=%s\ncookie=%s\nhttps=%s\n' "$HTTP_HOST" "$REQUEST_URI" "$HTTP_COOKIE" "$HTTPS"
"#;

struct TestServer {
    tls_addr: SocketAddr,
    ca: rustls::RootCertStore,
    _dir: TempDir,
    child: Child,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl TestServer {
    async fn start() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name);

        for site in ["a", "b"] {
            std::fs::create_dir(path(site))?;
            std::fs::write(path(site).join("index.html"), format!("site {site}"))?;
            std::fs::write(path(site).join("env.php"), "<?php")?;
        }
        std::fs::write(path("a").join("big.bin"), vec![b'x'; BIG_FILE_SIZE])?;

        let php = path("php-cgi");
        std::fs::write(&php, FAKE_PHP)?;
        std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755))?;

        let cert = rcgen::generate_simple_self_signed(["a.test".into(), "b.test".into()])?;
        std::fs::write(path("cert.pem"), cert.cert.pem())?;
        std::fs::write(path("key.pem"), cert.key_pair.serialize_pem())?;
        let mut ca = rustls::RootCertStore::empty();
        ca.add(cert.cert.der().clone())?;

        let addr = reserve_local_addr()?;
        let tls_addr = reserve_local_addr()?;
        let root = dir.path().display();
        let config = format!(
            r#"
[server]
listen = "{addr}"
listen_ssl = "{tls_addr}"
keepalive_timeout = {idle}

[ssl]
cert = "{root}/cert.pem"
key = "{root}/key.pem"

[php]
enable = true
mode = "cgi"
binary_path = "{root}/php-cgi"

[cache]
enable = true

[[virtualhost]]
domain = "a.test"
root = "{root}/a"
index = ["index.html"]

[[virtualhost]]
domain = "b.test"
root = "{root}/b"
index = ["index.html"]
"#,
            idle = IDLE_TIMEOUT.as_secs(),
        );
        std::fs::write(path("veloserve.toml"), config)?;

        let child = Command::new(env!("CARGO_BIN_EXE_veloserve"))
            .arg("--config")
            .arg(path("veloserve.toml"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start veloserve")?;

        let server = Self {
            tls_addr,
            ca,
            _dir: dir,
            child,
        };
        for _ in 0..100 {
            if server.tls(&[b"h2"]).await.is_ok() {
                return Ok(server);
            }
            sleep(Duration::from_millis(50)).await;
        }
        bail!("server did not become ready on {tls_addr}")
    }

    async fn tls(&self, alpn: &[&[u8]]) -> Result<TlsStream<TcpStream>> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(self.ca.clone())
            .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();

        let tcp = TcpStream::connect(self.tls_addr).await?;
        let name = ServerName::try_from("a.test")?;
        Ok(TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await?)
    }

    /// Open an HTTP/2 connection. The task ends when the connection does.
    async fn h2(&self) -> Result<(SendRequest<Empty<Bytes>>, tokio::task::JoinHandle<()>)> {
        let stream = self.tls(&[b"h2", b"http/1.1"]).await?;
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        let (sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await?;
        let task = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok((sender, task))
    }
}

async fn send(
    sender: &mut SendRequest<Empty<Bytes>>,
    method: Method,
    uri: &str,
    cookies: &[&str],
) -> Result<Response<hyper::body::Incoming>> {
    let mut request = Request::builder().method(method).uri(uri);
    for cookie in cookies {
        request = request.header("cookie", *cookie);
    }
    Ok(sender.send_request(request.body(Empty::new())?).await?)
}

async fn get(
    sender: &mut SendRequest<Empty<Bytes>>,
    uri: &str,
    cookies: &[&str],
) -> Result<String> {
    let response = send(sender, Method::GET, uri, cookies).await?;
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    let body = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(body.to_vec())?)
}

#[tokio::test]
async fn requests_reach_the_virtual_host_named_by_authority() -> Result<()> {
    let server = TestServer::start().await?;
    let (mut sender, _conn) = server.h2().await?;

    // Twice, so the second round is answered from the page cache if at all
    // possible: entries of one host must not be served for the other.
    for _ in 0..2 {
        assert_eq!(get(&mut sender, "https://a.test/", &[]).await?, "site a");
        assert_eq!(get(&mut sender, "https://b.test/", &[]).await?, "site b");
        for host in ["a.test", "b.test"] {
            let env = get(&mut sender, &format!("https://{host}/env.php"), &[]).await?;
            assert!(env.contains(&format!("host={host}\n")), "{host}: {env}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn php_sees_an_ordinary_request() -> Result<()> {
    let server = TestServer::start().await?;
    let (mut sender, _conn) = server.h2().await?;

    let env = get(
        &mut sender,
        "https://a.test/env.php?x=1",
        &["theme=dark", "PHPSESSID=abc"],
    )
    .await?;
    assert_eq!(
        env,
        "host=a.test\nuri=/env.php?x=1\ncookie=theme=dark; PHPSESSID=abc\nhttps=on\n"
    );
    Ok(())
}

/// The session cookie arrives in its own header, after another cookie. The page
/// must not be stored and shown to the next visitor.
#[tokio::test]
async fn split_session_cookie_keeps_a_page_out_of_the_cache() -> Result<()> {
    let server = TestServer::start().await?;
    let (mut sender, _conn) = server.h2().await?;

    let url = "https://a.test/env.php";
    let private = get(&mut sender, url, &["theme=dark", "PHPSESSID=secret"]).await?;
    assert!(private.contains("secret"), "{private}");
    let public = get(&mut sender, url, &["theme=dark"]).await?;
    assert!(!public.contains("secret"), "{public}");

    // The page is cacheable in itself, so it was the cookie that kept it out.
    let response = send(&mut sender, Method::GET, url, &[]).await?;
    assert_eq!(response.headers()["x-cache"], "HIT");
    Ok(())
}

#[tokio::test]
async fn head_has_a_length_but_no_body() -> Result<()> {
    let server = TestServer::start().await?;
    let (mut sender, _conn) = server.h2().await?;

    let response = send(&mut sender, Method::HEAD, "https://a.test/big.bin", &[]).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-length"],
        BIG_FILE_SIZE.to_string()
    );
    assert!(response.into_body().collect().await?.to_bytes().is_empty());
    Ok(())
}

#[tokio::test]
async fn clients_without_h2_get_http11() -> Result<()> {
    let server = TestServer::start().await?;
    for alpn in [&[][..], &[&b"http/1.1"[..]][..]] {
        let mut stream = server.tls(alpn).await?;
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: b.test\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = Vec::new();
        timeout(PATIENCE, stream.read_to_end(&mut response)).await??;
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("site b"), "{response}");
    }
    Ok(())
}

#[tokio::test]
async fn idle_connections_are_closed() -> Result<()> {
    let server = TestServer::start().await?;

    // One that was used and then went quiet.
    let (mut sender, conn) = server.h2().await?;
    get(&mut sender, "https://a.test/", &[]).await?;
    timeout(PATIENCE, conn)
        .await
        .context("idle HTTP/2 connection was never closed")??;

    // One that never even sends the HTTP/2 preface.
    let mut silent = server.tls(&[b"h2"]).await?;
    let mut sink = Vec::new();
    let _ = timeout(PATIENCE, silent.read_to_end(&mut sink))
        .await
        .context("silent HTTP/2 connection was never closed")?;
    Ok(())
}

/// A client that reads slowly is not idle: its download must survive longer
/// than `keepalive_timeout`.
#[tokio::test]
async fn a_paused_download_is_not_idle() -> Result<()> {
    let server = TestServer::start().await?;
    let (mut sender, _conn) = server.h2().await?;

    let response = send(&mut sender, Method::GET, "https://a.test/big.bin", &[]).await?;
    sleep(IDLE_TIMEOUT * 3).await;
    let body = response.into_body().collect().await?.to_bytes();
    assert_eq!(body.len(), BIG_FILE_SIZE);
    Ok(())
}

fn reserve_local_addr() -> Result<SocketAddr> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

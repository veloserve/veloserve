//! What a PHP script sends must reach the client: every header it sets, and its
//! body byte for byte (#77).
//!
//! The fake php-cgi prints the requested "script" as it is, so each test writes
//! the raw CGI output it needs. Every test runs in CGI mode and through vephp.
#![cfg(unix)]

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{HeaderMap, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

mod common;
use common::reserve_local_addr;

const FAKE_PHP: &str = "#!/bin/sh\nfor script; do :; done\nexec cat \"$script\"\n";

struct Server {
    addr: SocketAddr,
    work: TempDir,
    children: Vec<Child>,
}

impl Server {
    async fn start(mode: &str) -> Result<Self> {
        let work = tempfile::tempdir().context("create work dir")?;
        let docroot = work.path().join("www");
        let php = work.path().join("php-cgi");
        let socket = work.path().join("vephp.sock");
        std::fs::create_dir(&docroot)?;
        std::fs::write(&php, FAKE_PHP)?;
        std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755))?;

        let addr = reserve_local_addr()?;
        let mut server = Self {
            addr,
            work,
            children: Vec::new(),
        };

        if mode == "socket" {
            server.spawn(
                Command::new(env!("CARGO_BIN_EXE_vephp"))
                    .arg("-s")
                    .arg(&socket)
                    .arg("--docroot")
                    .arg(&docroot)
                    .arg("--php")
                    .arg(&php),
            )?;
            for _ in 0..100 {
                if socket.exists() {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
            ensure!(socket.exists(), "vephp did not create its socket");
        }

        let config = server.work.path().join("veloserve.toml");
        std::fs::write(
            &config,
            format!(
                r#"
[server]
listen = "{addr}"

[php]
enable = true
mode = "{mode}"
socket_path = "{}"
binary_path = "{}"

[cache]
enable = true
l2_enabled = false

[[virtualhost]]
domain = "*"
root = "{}"
"#,
                socket.display(),
                php.display(),
                docroot.display()
            ),
        )?;
        server.spawn(
            Command::new(env!("CARGO_BIN_EXE_veloserve"))
                .arg("--config")
                .arg(&config),
        )?;
        wait_until_ready(addr).await?;
        Ok(server)
    }

    fn spawn(&mut self, command: &mut Command) -> Result<()> {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start process")?;
        self.children.push(child);
        Ok(())
    }

    fn write_script(&self, name: &str, output: &[u8]) -> Result<()> {
        std::fs::write(self.work.path().join("www").join(name), output).context("write script")
    }

    async fn get(&self, path: &str) -> Result<(StatusCode, HeaderMap, Bytes)> {
        let client: Client<_, Full<Bytes>> =
            Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let request = Request::builder()
            .uri(format!("http://{}{}", self.addr, path))
            .body(Full::new(Bytes::new()))?;
        let (parts, body) = client.request(request).await?.into_parts();
        Ok((
            parts.status,
            parts.headers,
            body.collect().await?.to_bytes(),
        ))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `.phtml` files used to be sent as source code.
#[tokio::test]
async fn php_source_is_never_sent() -> Result<()> {
    for mode in ["cgi", "socket"] {
        let server = Server::start(mode).await?;

        // The fake php-cgi prints the file, so its header shows that it ran.
        let output = b"Content-Type: text/plain\r\nX-Ran: yes\r\n\r\nran";
        for name in ["a.phtml", "b.PHTML", "c.php"] {
            server.write_script(name, output)?;
            let (status, headers, body) = server.get(&format!("/{}", name)).await?;
            assert_eq!(status, StatusCode::OK, "{} {}", mode, name);
            assert!(headers.contains_key("x-ran"), "{} {}", mode, name);
            assert_eq!(&body[..], b"ran", "{} {}", mode, name);
        }

        for name in ["a.phps", "b.php5", "c.PHP7"] {
            server.write_script(name, b"<?php $password = 'SECRET';")?;
            let (status, _, body) = server.get(&format!("/{}", name)).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", mode, name);
            assert!(!String::from_utf8_lossy(&body).contains("SECRET"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn php_headers_reach_the_client() -> Result<()> {
    let sent = [
        ("content-disposition", "attachment; filename=\"order.csv\""),
        ("etag", "\"abc\""),
        ("last-modified", "Sun, 13 Dec 2026 10:00:00 GMT"),
        ("vary", "Accept"),
        (
            "link",
            "<https://example.com/wp-json/>; rel=\"https://api.w.org/\"",
        ),
        ("access-control-allow-origin", "https://example.com"),
        ("content-security-policy", "default-src 'self'"),
        ("strict-transport-security", "max-age=31536000"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex"),
    ];
    let mut output = String::from("Status: 201 Created\r\n");
    for (name, value) in sent {
        output += &format!("{name}: {value}\r\n");
    }
    // The wrong length, and framing a script has no say in.
    output += "Set-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 3\r\n";
    output += "Transfer-Encoding: chunked\r\nX-Veloserve-Internal-Error: 1\r\n";
    output += "Content-Type: text/csv\r\n\r\nid,total\n";

    for mode in ["cgi", "socket"] {
        let server = Server::start(mode).await?;
        server.write_script("export.php", output.as_bytes())?;

        let (status, headers, body) = server.get("/export.php").await?;

        assert_eq!(status, StatusCode::CREATED, "{mode}");
        for (name, value) in sent {
            assert_eq!(headers[name], value, "{mode}: {name}");
        }
        assert_eq!(headers.get_all("set-cookie").iter().count(), 2, "{mode}");
        assert_eq!(headers["content-type"], "text/csv", "{mode}");
        assert_eq!(headers["content-length"], "9", "{mode}");
        assert!(!headers.contains_key("transfer-encoding"), "{mode}");
        assert!(!headers.contains_key("x-veloserve-internal-error"));
        assert_eq!(body, "id,total\n", "{mode}");
    }
    Ok(())
}

#[tokio::test]
async fn binary_bodies_arrive_unchanged() -> Result<()> {
    // Every byte value, so plenty of it is not valid UTF-8.
    let image: Vec<u8> = (0..=255u8).cycle().take(100_000).collect();
    let output = [b"Content-Type: image/png\r\n\r\n", image.as_slice()].concat();

    for mode in ["cgi", "socket"] {
        let server = Server::start(mode).await?;
        server.write_script("image.php", &output)?;

        let (status, _, body) = server.get("/image.php").await?;

        assert_eq!(status, StatusCode::OK, "{mode}");
        assert!(body == image, "{mode}: the body was changed on the way");
    }
    Ok(())
}

#[tokio::test]
async fn a_page_is_cached_only_when_every_visitor_may_get_it() -> Result<()> {
    let server = Server::start("cgi").await?;
    let page = |headers: &str| format!("Content-Type: text/html\r\n{headers}\r\n<p>hi</p>");
    server.write_script(
        "plain.php",
        page("Link: </a.css>; rel=preload\r\n").as_bytes(),
    )?;
    server.write_script("language.php", page("Vary: Accept-Language\r\n").as_bytes())?;
    server.write_script("gzip.php", page("Content-Encoding: gzip\r\n").as_bytes())?;

    // A page is not served from the cache in the moment its file changed.
    sleep(Duration::from_millis(60)).await;

    server.get("/plain.php").await?;
    let (_, headers, _) = server.get("/plain.php").await?;
    assert_eq!(headers["x-cache"], "HIT");
    assert_eq!(headers["link"], "</a.css>; rel=preload");

    for path in ["/language.php", "/gzip.php"] {
        server.get(path).await?;
        let (_, headers, _) = server.get(path).await?;
        assert!(!headers.contains_key("x-cache"), "{path} was cached");
    }
    Ok(())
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

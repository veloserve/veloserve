//! `[server] listen = "unix:/path"`, driven against the real binary.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tempfile::TempDir;

/// Obviously-fake credential; never a real secret.
const TOKEN: &str = "integration-test-token";

/// Stands in for php-cgi and reports the connection details PHP would see.
const FAKE_PHP: &str = r#"#!/bin/sh
cat > /dev/null
printf 'Content-Type: text/html\r\n\r\n'
printf 'addr=%s host=%s https=%s' "$REMOTE_ADDR" "$HTTP_HOST" "$HTTPS"
"#;

struct Site {
    dir: TempDir,
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Site {
    /// `server_config` goes into `[server]`; `SOCK` stands for the socket path.
    fn new(server_config: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().display();
        std::fs::create_dir(dir.path().join("www"))?;
        std::fs::write(dir.path().join("www/index.html"), "hello")?;
        std::fs::write(dir.path().join("www/env.php"), "<?php")?;
        let php = dir.path().join("php-cgi");
        std::fs::write(&php, FAKE_PHP)?;
        std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755))?;

        let server_config = server_config.replace("SOCK", &format!("{root}/http.sock"));
        std::fs::write(
            dir.path().join("veloserve.toml"),
            format!(
                r#"
[server]
{server_config}

[api]
tokens = ["{TOKEN}"]

[php]
enable = true
mode = "cgi"
binary_path = "{root}/php-cgi"

[cache]
enable = true

[[virtualhost]]
domain = "site.test"
root = "{root}/www"
index = ["index.html"]
"#
            ),
        )?;
        Ok(Self { dir })
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("http.sock")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_veloserve"));
        command
            .arg("--config")
            .arg(self.dir.path().join("veloserve.toml"));
        command
    }

    fn start(&self) -> Result<Server> {
        let child = self
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start veloserve")?;
        let server = Server(child);
        for _ in 0..100 {
            if get(UnixStream::connect(self.socket()), "/health").is_ok() {
                return Ok(server);
            }
            sleep(Duration::from_millis(50));
        }
        bail!("server did not answer on {}", self.socket().display())
    }

    /// Run a server that is expected to refuse to start.
    fn start_refused(&self) -> Result<Output> {
        let mut child = self
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        for _ in 0..100 {
            if child.try_wait()?.is_some() {
                return Ok(child.wait_with_output()?);
            }
            sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        bail!("server started although it should have refused")
    }
}

fn get<S: Read + Write>(stream: std::io::Result<S>, path: &str) -> Result<String> {
    request(stream, path, "")
}

fn request<S: Read + Write>(
    stream: std::io::Result<S>,
    path: &str,
    headers: &str,
) -> Result<String> {
    let mut stream = stream?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: site.test\r\n{headers}Connection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn free_tcp_addr() -> Result<SocketAddr> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

fn mode(path: &Path) -> Result<u32> {
    Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
}

#[test]
fn serves_files_and_php_over_a_unix_socket() -> Result<()> {
    let site = Site::new(r#"listen = "unix:SOCK""#)?;
    let _server = site.start()?;

    let page = get(UnixStream::connect(site.socket()), "/")?;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.ends_with("hello"), "{page}");

    let env = get(UnixStream::connect(site.socket()), "/env.php")?;
    assert!(
        env.contains("addr=127.0.0.1 host=site.test https=off"),
        "{env}"
    );
    Ok(())
}

#[test]
fn listens_on_tcp_and_unix_together() -> Result<()> {
    let tcp = free_tcp_addr()?;
    let site = Site::new(&format!(
        "listen = [\"{tcp}\", \"unix:SOCK\"]\nunix_socket_mode = \"0600\""
    ))?;
    let _server = site.start()?;

    assert!(get(UnixStream::connect(site.socket()), "/")?.ends_with("hello"));
    assert!(get(TcpStream::connect(tcp), "/")?.ends_with("hello"));
    assert_eq!(mode(&site.socket())?, 0o600);
    Ok(())
}

#[test]
fn restarts_after_being_killed() -> Result<()> {
    let site = Site::new(r#"listen = "unix:SOCK""#)?;
    drop(site.start()?);
    assert!(site.socket().exists(), "a killed server leaves its socket");

    let _server = site.start()?;
    Ok(())
}

#[test]
fn refuses_to_take_over_a_running_server() -> Result<()> {
    let site = Site::new(r#"listen = "unix:SOCK""#)?;
    let _server = site.start()?;

    let output = site.start_refused()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("another process"), "{stderr}");
    assert!(get(UnixStream::connect(site.socket()), "/")?.ends_with("hello"));
    Ok(())
}

/// With no TCP listener, both the CLI and the server's own warmer have to go
/// through the socket.
#[test]
fn cache_warming_works_without_tcp() -> Result<()> {
    let site = Site::new(r#"listen = "unix:SOCK""#)?;
    let _server = site.start()?;

    let output = site
        .command()
        .args(["cache", "warm", "--url", "http://site.test/env.php"])
        .args(["--api-token", TOKEN, "--api"])
        .arg(format!("unix:{}", site.socket().display()))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    for _ in 0..100 {
        let stats = request(
            UnixStream::connect(site.socket()),
            "/api/v1/cache/stats",
            &format!("Authorization: Bearer {TOKEN}\r\n"),
        )?;
        if stats.contains("\"success_total\": 1") {
            let page = get(UnixStream::connect(site.socket()), "/env.php")?;
            assert!(page.to_lowercase().contains("x-cache: hit"), "{page}");
            return Ok(());
        }
        assert!(stats.contains("success_total"), "{stats}");
        sleep(Duration::from_millis(50));
    }
    bail!("the page was never warmed")
}

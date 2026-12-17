//! SIGHUP applies a changed configuration without a restart (issue #52).
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use tempfile::TempDir;

mod common;
use common::reserve_local_addr;

const PAGE: &str = "/index.html";

struct Server {
    dir: TempDir,
    addr: SocketAddr,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// Start with sites `one` and `two` on disk and `config` as the sections
    /// after `[server] listen`. `DIR` stands for the server's directory.
    fn start(config: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        for site in ["one", "two"] {
            std::fs::create_dir(dir.path().join(site))?;
            std::fs::write(dir.path().join(site).join("index.html"), site)?;
        }
        let addr = reserve_local_addr()?;
        write_config(&dir, &addr.to_string(), config)?;
        let log = std::fs::File::create(dir.path().join("log"))?;
        let child = command(&dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .context("start veloserve")?;
        let server = Self { dir, addr, child };
        server.wait_for_log("Server listening on", 1)?;
        Ok(server)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn wait_for_log(&self, text: &str, count: usize) -> Result<()> {
        for _ in 0..200 {
            if self.log().matches(text).count() >= count {
                return Ok(());
            }
            sleep(Duration::from_millis(25));
        }
        bail!("no {count}x {text:?} in the log:\n{}", self.log())
    }

    fn reload_command(&self) -> Result<Output> {
        Ok(command(&self.dir).args(["config", "reload"]).output()?)
    }

    /// Write the configuration, ask for a reload and wait until it is applied.
    fn reload(&self, config: &str) -> Result<()> {
        self.reload_listening(&self.addr.to_string(), config)
    }

    fn reload_listening(&self, listen: &str, config: &str) -> Result<()> {
        let done = self.log().matches("Configuration reloaded").count();
        write_config(&self.dir, listen, config)?;
        let output = self.reload_command()?;
        ensure!(output.status.success(), "{output:?}");
        self.wait_for_log("Configuration reloaded", done + 1)
    }

    /// Same, for a configuration the server has to turn down.
    fn reload_refused(&self, listen: &str, config: &str) -> Result<()> {
        write_config(&self.dir, listen, config)?;
        self.hangup()?;
        self.wait_for_log("Reload failed, keeping the current configuration", 1)?;
        assert!(!self.log().contains("Configuration reloaded"));
        Ok(())
    }

    fn hangup(&self) -> Result<()> {
        let pid = self.child.id().to_string();
        ensure!(Command::new("kill")
            .args(["-HUP", &pid])
            .status()?
            .success());
        Ok(())
    }

    fn get(&self, host: &str, path: &str) -> Result<String> {
        get(TcpStream::connect(self.addr)?, host, path)
    }
}

fn write_config(dir: &TempDir, listen: &str, config: &str) -> Result<()> {
    let config = format!("[server]\nlisten = \"{listen}\"\n{config}");
    let config = config.replace("DIR", &dir.path().display().to_string());
    std::fs::write(dir.path().join("veloserve.toml"), config)?;
    Ok(())
}

fn command(dir: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_veloserve"));
    command
        .arg("--config")
        .arg(dir.path().join("veloserve.toml"))
        .arg("--pid-file")
        .arg(dir.path().join("veloserve.pid"));
    command
}

fn site(domain: &str, root: &str) -> String {
    format!("[[virtualhost]]\ndomain = \"{domain}\"\nroot = \"DIR/{root}\"\n")
}

/// PHP off and the disk cache kept inside the test's directory.
const BASE: &str = "[php]\nenable = false\n[cache]\ndisk_path = \"DIR/cache\"\n";

fn get(stream: impl Read + Write, host: &str, path: &str) -> Result<String> {
    let mut stream = stream;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn body(response: &str) -> &str {
    response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

#[test]
fn a_changed_site_is_served_and_its_cached_pages_are_dropped() -> Result<()> {
    let sites = |a: &str| format!("{BASE}{}{}", site("a.test", a), site("b.test", "one"));
    let server = Server::start(&sites("one"))?;
    for host in ["a.test", "b.test"] {
        server.get(host, PAGE)?;
        assert!(server.get(host, PAGE)?.contains("x-cache: HIT"));
    }

    server.reload(&sites("two"))?;

    assert_eq!(body(&server.get("a.test", PAGE)?), "two");
    let unchanged = server.get("b.test", PAGE)?;
    assert!(unchanged.contains("x-cache: HIT"), "{unchanged}");
    Ok(())
}

#[test]
fn sites_can_be_added_and_removed() -> Result<()> {
    let catch_all = site("*", "one");
    let server = Server::start(&format!("{BASE}{catch_all}"))?;
    // Cached for the new domain before it has a site of its own.
    assert_eq!(body(&server.get("new.test", PAGE)?), "one");

    let added = site("new.test", "two");
    server.reload(&format!("{BASE}{added}{catch_all}"))?;
    assert_eq!(body(&server.get("new.test", PAGE)?), "two");

    server.reload(&format!("{BASE}{catch_all}"))?;
    assert_eq!(body(&server.get("new.test", PAGE)?), "one");
    Ok(())
}

#[test]
fn an_open_connection_survives_and_follows_the_reload() -> Result<()> {
    let server = Server::start(&format!("{BASE}{}", site("*", "one")))?;
    let mut stream = TcpStream::connect(server.addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut ask = |expected: &str| -> Result<()> {
        write!(stream, "GET {PAGE} HTTP/1.1\r\nHost: a.test\r\n\r\n")?;
        let mut response = Vec::new();
        while !response.ends_with(expected.as_bytes()) {
            let mut byte = [0];
            stream
                .read_exact(&mut byte)
                .with_context(|| String::from_utf8_lossy(&response).into_owned())?;
            response.push(byte[0]);
        }
        Ok(())
    };
    ask("\r\n\r\none")?;
    server.reload(&format!("{BASE}{}", site("*", "two")))?;
    ask("\r\n\r\ntwo")
}

#[test]
fn an_invalid_configuration_changes_nothing() -> Result<()> {
    let server = Server::start(&format!("{BASE}{}", site("*", "one")))?;
    let broken = format!("{BASE}{}[[virtualhost", site("*", "two"));
    server.reload_refused(&server.addr.to_string(), &broken)?;
    assert_eq!(body(&server.get("a.test", PAGE)?), "one");

    // The command says so itself instead of leaving it to the log.
    let output = server.reload_command()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(stderr.contains("configuration is invalid"), "{stderr}");

    // And a corrected file still gets through.
    server.reload(&format!("{BASE}{}", site("*", "two")))?;
    assert_eq!(body(&server.get("a.test", PAGE)?), "two");
    Ok(())
}

#[test]
fn the_listen_address_can_change() -> Result<()> {
    let config = format!("{BASE}{}", site("*", "one"));
    let server = Server::start(&config)?;
    let new_addr = reserve_local_addr()?;
    server.reload_listening(&new_addr.to_string(), &config)?;

    assert_eq!(body(&get(TcpStream::connect(new_addr)?, "a", PAGE)?), "one");
    // The old socket closes once its task has been cancelled.
    for _ in 0..100 {
        if TcpStream::connect(server.addr).is_err() {
            return Ok(());
        }
        sleep(Duration::from_millis(20));
    }
    bail!("still listening on the old address")
}

#[test]
fn a_busy_listen_address_changes_nothing() -> Result<()> {
    let server = Server::start(&format!("{BASE}{}", site("*", "one")))?;
    let busy = std::net::TcpListener::bind("127.0.0.1:0")?;
    let config = format!("{BASE}{}", site("*", "two"));
    server.reload_refused(&busy.local_addr()?.to_string(), &config)?;
    assert_eq!(body(&server.get("a.test", PAGE)?), "one");
    Ok(())
}

#[test]
fn php_settings_are_applied_unless_they_break_php() -> Result<()> {
    let php = |binary: &str| {
        format!(
            "[php]\nbinary_path = \"DIR/{binary}\"\n[cache]\nenable = false\n{}",
            site("*", "one")
        )
    };
    let server = Server::start(&format!("{BASE}{}", site("*", "one")))?;
    std::fs::write(server.path("one/a.php"), "<?php")?;
    for version in ["php-a", "php-b"] {
        let script = format!("#!/bin/sh\nprintf 'Content-Type: text/html\\r\\n\\r\\n{version}'\n");
        std::fs::write(server.path(version), script)?;
        std::fs::set_permissions(server.path(version), PermissionsExt::from_mode(0o755))?;
    }

    for version in ["php-a", "php-b"] {
        server.reload(&php(version))?;
        assert_eq!(body(&server.get("a.test", "/a.php")?), version);
    }

    write_config(&server.dir, &server.addr.to_string(), &php("missing"))?;
    server.hangup()?;
    server.wait_for_log("PHP does not work with the new [php] settings", 1)?;
    assert_eq!(body(&server.get("a.test", "/a.php")?), "php-b");
    Ok(())
}

#[test]
fn certificates_are_loaded_and_renewed() -> Result<()> {
    let server = Server::start(&format!("{BASE}{}", site("a.test", "one")))?;
    let https = reserve_local_addr()?;
    let config = format!(
        "listen_ssl = \"{https}\"\n{BASE}{}ssl_certificate = \"DIR/crt\"\nssl_certificate_key = \"DIR/key\"\n",
        site("a.test", "one")
    );

    // The first certificate turns HTTPS on, a later one replaces it.
    for _ in 0..2 {
        let issued = rcgen::generate_simple_self_signed(vec!["a.test".to_string()])?;
        std::fs::write(server.path("crt"), issued.cert.pem())?;
        std::fs::write(server.path("key"), issued.key_pair.serialize_pem())?;
        server.reload(&config)?;

        let mut roots = rustls::RootCertStore::empty();
        roots.add(issued.cert.der().clone())?;
        #[allow(deprecated)] // the same provider as the server
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connection = rustls::ClientConnection::new(Arc::new(client), "a.test".try_into()?)?;
        let stream = rustls::StreamOwned::new(connection, TcpStream::connect(https)?);
        assert_eq!(body(&get(stream, "a.test", PAGE)?), "one");
    }

    // A half-written certificate must not take HTTPS down.
    std::fs::write(server.path("crt"), "")?;
    server.hangup()?;
    server.wait_for_log("HTTPS would stop working", 1)?;
    TcpStream::connect(https)?;
    Ok(())
}

#[test]
fn the_pid_file_finds_only_a_running_server() -> Result<()> {
    let mut server = Server::start(&format!("{BASE}{}", site("*", "one")))?;
    let pid = server.child.id();
    let status = |server: &Server| -> Result<String> {
        let output = command(&server.dir).arg("status").output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    assert!(status(&server)?.contains(&format!("PID: {pid}")));

    server.child.kill()?;
    server.child.wait()?;
    assert!(server.path("veloserve.pid").exists());
    assert!(status(&server)?.contains("Not running"));
    assert!(!server.reload_command()?.status.success());
    Ok(())
}

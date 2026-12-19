//! The commands of the quick start: a directory served without a configuration.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{bail, Context, Result};

mod common;
use common::reserve_local_addr;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn veloserve(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_veloserve"));
    command.args(args).stdin(Stdio::null());
    command
}

fn run(args: &[&str]) -> Result<Output> {
    veloserve(args).output().context("run veloserve")
}

fn get(addr: SocketAddr, path: &str) -> Result<String> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: any.test\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
fn start_with_root_serves_the_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let page = dir.path().join("index.html");
    std::fs::write(&page, "first version")?;
    let addr = reserve_local_addr()?;

    let _server = Running(
        // Relative, as in the documentation.
        veloserve(&["start", "--root", ".", "--listen", &addr.to_string()])
            .current_dir(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    for attempt in 0.. {
        if TcpStream::connect(addr).is_ok() {
            break;
        }
        if attempt == 200 {
            bail!("the server did not start");
        }
        sleep(Duration::from_millis(25));
    }

    assert!(get(addr, "/")?.ends_with("first version"));
    // Not cached: a changed file shows up at once.
    std::fs::write(&page, "second version")?;
    assert!(get(addr, "/")?.ends_with("second version"));
    Ok(())
}

#[test]
fn start_with_root_refuses_what_it_cannot_do() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().to_str().context("path")?;

    for (args, message) in [
        (vec!["start", "--root", "/no/such/dir"], "/no/such/dir"),
        (vec!["start", "--listen", "127.0.0.1:1"], "--root"),
        (vec!["start", "--root", root, "--listen", "x"], "IP:port"),
        (
            vec!["start", "--root", root, "--config", "x.toml"],
            "either --root or --config",
        ),
    ] {
        let output = run(&args)?;
        assert!(!output.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{args:?}: {error}");
    }
    Ok(())
}

#[test]
fn config_is_accepted_before_and_after_the_command() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("veloserve.toml");
    std::fs::write(&file, "[server]\nlisten = \"127.0.0.1:12345\"\n")?;
    let file = file.to_str().context("path")?;

    for args in [
        ["--config", file, "config", "test"],
        ["config", "test", "--config", file],
    ] {
        let output = run(&args)?;
        assert!(output.status.success(), "{args:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("127.0.0.1:12345"), "{args:?}: {text}");
    }
    Ok(())
}

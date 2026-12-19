//! A cached page is made again when its file changed, whatever changed it.
//!
//! The fake php-cgi prints the requested script as it is.
#![cfg(unix)]

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

mod common;
use common::reserve_local_addr;

const FAKE_PHP: &str = "#!/bin/sh\nfor script; do :; done\nexec cat \"$script\"\n";

struct Server {
    addr: SocketAddr,
    work: TempDir,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(config: &Path) -> Result<Child> {
    Command::new(env!("CARGO_BIN_EXE_veloserve"))
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start veloserve")
}

impl Server {
    /// `layers` are the cache settings to test.
    async fn start(layers: &str) -> Result<Self> {
        let work = tempfile::tempdir()?;
        let docroot = work.path().join("www");
        let php = work.path().join("php-cgi");
        std::fs::create_dir(&docroot)?;
        std::fs::write(&php, FAKE_PHP)?;
        std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755))?;

        let addr = reserve_local_addr()?;
        let config = work.path().join("veloserve.toml");
        std::fs::write(
            &config,
            format!(
                r#"
[server]
listen = "{addr}"

[php]
enable = true
mode = "cgi"
binary_path = "{}"

[cache]
enable = true
disk_path = "{}"
{layers}

[[virtualhost]]
domain = "*"
root = "{}"
"#,
                php.display(),
                work.path().join("cache").display(),
                docroot.display()
            ),
        )?;
        let child = spawn(&config)?;
        let server = Self { addr, work, child };
        server.ready().await?;
        Ok(server)
    }

    async fn ready(&self) -> Result<()> {
        for _ in 0..100 {
            if TcpStream::connect(self.addr).await.is_ok() {
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
        bail!("veloserve did not start")
    }

    async fn restart(&mut self) -> Result<()> {
        self.child.kill()?;
        self.child.wait()?;
        self.child = spawn(&self.work.path().join("veloserve.toml"))?;
        self.ready().await
    }

    /// Writes a page and waits until a request is certainly later than that.
    async fn write(&self, name: &str, text: &str) -> Result<()> {
        let text = if name.ends_with(".php") {
            format!("Content-Type: text/html\r\n\r\n{text}")
        } else {
            text.to_string()
        };
        std::fs::write(self.file(name), text)?;
        sleep(Duration::from_millis(60)).await;
        Ok(())
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.work.path().join("www").join(name)
    }

    /// The body, and whether it came from the cache.
    async fn get(&self, path: &str) -> Result<(String, bool)> {
        let mut stream = TcpStream::connect(self.addr).await?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: site.test\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        let (head, body) = response.split_once("\r\n\r\n").context("no HTTP answer")?;
        let hit = head.to_ascii_lowercase().contains("x-cache: hit");
        Ok((body.to_string(), hit))
    }

    async fn expect(&self, path: &str, body: &str, hit: bool) -> Result<()> {
        let answer = self.get(path).await?;
        if answer != (body.to_string(), hit) {
            bail!("{path}: expected {body:?} with hit={hit}, got {answer:?}");
        }
        Ok(())
    }
}

#[tokio::test]
async fn an_edited_page_shows_at_once() -> Result<()> {
    for layers in ["l2_enabled = false", "l1_enabled = false", ""] {
        let server = Server::start(layers).await?;
        for (name, path) in [("page.php", "/page.php"), ("page.html", "/page.html")] {
            server.write(name, "old").await?;
            server.expect(path, "old", false).await?;
            server.expect(path, "old", true).await?;

            server.write(name, "new").await?;
            server.expect(path, "new", false).await.context(layers)?;
            server.expect(path, "new", true).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn pages_on_disk_are_checked_after_a_restart() -> Result<()> {
    let mut server = Server::start("").await?;
    server.write("same.php", "same").await?;
    server.write("edited.php", "old").await?;
    server.expect("/same.php", "same", false).await?;
    server.expect("/edited.php", "old", false).await?;

    server.write("edited.php", "new").await?;
    server.restart().await?;
    server.expect("/same.php", "same", true).await?;
    server.expect("/edited.php", "new", false).await
}

/// Copying tools keep the old modification time of the new file.
#[tokio::test]
async fn an_old_modification_time_does_not_hide_a_change() -> Result<()> {
    let server = Server::start("").await?;
    server.write("page.php", "old").await?;
    server.expect("/page.php", "old", false).await?;

    server
        .write("upload.tmp", "Content-Type: text/html\r\n\r\nnew")
        .await?;
    let past = SystemTime::now() - Duration::from_secs(86_400);
    std::fs::File::options()
        .write(true)
        .open(server.file("upload.tmp"))?
        .set_modified(past)?;
    std::fs::rename(server.file("upload.tmp"), server.file("page.php"))?;
    sleep(Duration::from_millis(60)).await;
    server.expect("/page.php", "new", false).await
}

#[tokio::test]
async fn new_and_deleted_files_change_which_page_is_shown() -> Result<()> {
    let server = Server::start("").await?;
    server.write("index.html", "html").await?;
    server.expect("/", "html", false).await?;
    server.expect("/", "html", true).await?;

    // index.php comes before index.html.
    server.write("index.php", "php").await?;
    server.expect("/", "php", false).await?;
    server.expect("/", "php", true).await?;

    // Without a file of its own, the address is answered by index.php.
    server.expect("/about.html", "php", false).await?;
    server.expect("/about.html", "php", true).await?;
    server.write("about.html", "about").await?;
    server.expect("/about.html", "about", false).await?;

    std::fs::remove_file(server.file("about.html"))?;
    server.expect("/about.html", "php", false).await?;
    std::fs::remove_file(server.file("index.php"))?;
    server.expect("/", "html", false).await
}

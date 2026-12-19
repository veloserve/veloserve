//! Regression tests for document-root containment.
//!
//! A request must never be able to read a file outside the vhost's document
//! root, whether by percent-encoding a path separator, by `..`, or by following
//! a symlink that points out of the root.

use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use tempfile::TempDir;
use tokio::time::sleep;

const SECRET: &str = "SECRET-OUTSIDE-DOCROOT";

struct TestServer {
    addr: SocketAddr,
    docroot: TempDir,
    outside: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    async fn start() -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(docroot.path().join("index.html"), "<h1>Hello</h1>")
            .context("write index.html")?;

        let outside = tempfile::tempdir().context("create temp outside dir")?;
        std::fs::write(outside.path().join("secret.txt"), SECRET).context("write secret")?;

        // A tenant-controlled symlink under the document root that points out
        // of it - the case lexical normalization alone cannot catch.
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), docroot.path().join("escape"))
            .context("create escape symlink")?;

        // A real directory whose index file is a symlink out of the root: the
        // directory passes containment, so the index file must be checked too.
        #[cfg(unix)]
        {
            let linked_index_dir = docroot.path().join("linked-index");
            std::fs::create_dir(&linked_index_dir).context("create linked-index dir")?;
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                linked_index_dir.join("index.html"),
            )
            .context("create symlinked index file")?;
        }

        let addr = reserve_local_addr().context("reserve local port")?;

        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\n\n[php]\nenable = false\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            docroot.path().to_string_lossy()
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
            docroot,
            outside,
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
async fn refuses_to_serve_files_outside_the_document_root() -> Result<()> {
    let server = TestServer::start().await?;

    let secret_path = server.outside.path().join("secret.txt");
    let encoded_secret = encode_path(&secret_path.to_string_lossy());
    let relative_to_root = pathdiff_to_root(&secret_path.to_string_lossy());

    let uris = vec![
        // The original bug: `%2F` survived the leading-slash trim, decoded into
        // a root component, and `Path::join` dropped the document root.
        format!("/{}", encoded_secret),
        format!("/%2e%2e/{}", encoded_secret),
        // Plain and encoded traversal out of the root.
        format!("/{}", relative_to_root),
        format!("/{}", encode_path(&relative_to_root)),
    ];

    // A symlink under the root that points outside it.
    #[cfg(unix)]
    let uris = {
        let mut uris = uris;
        uris.push("/escape/secret.txt".to_string());
        uris.push("/linked-index/".to_string());
        uris
    };

    for uri in uris {
        let (status, body) = get(server.addr, &uri).await?;

        assert_ne!(status, StatusCode::OK, "{} was served", uri);
        assert!(
            !body.contains(SECRET),
            "{} leaked a file outside the document root",
            uri
        );
    }

    // The same server still serves what it should.
    let (status, body) = get(server.addr, "/index.html").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Hello"));

    // And the document root is genuinely the parent of the leaked file, i.e.
    // the assertions above were not passing for the wrong reason.
    assert!(!secret_path.starts_with(server.docroot.path()));

    Ok(())
}

/// `.env`, `.git` and the like used to be served like any other file.
#[tokio::test]
async fn hidden_files_are_not_served() -> Result<()> {
    let server = TestServer::start().await?;
    let root = server.docroot.path();
    for dir in [".git", "shop/.svn", ".well-known/acme-challenge"] {
        std::fs::create_dir_all(root.join(dir))?;
    }
    let hidden = [
        ".env",
        ".htaccess",
        ".git/config",
        ".git/index.html",
        "shop/.svn/entries",
        ".well-known/.env",
    ];
    for file in hidden {
        std::fs::write(root.join(file), SECRET)?;
    }
    std::fs::write(root.join(".well-known/acme-challenge/token"), "proof")?;

    let mut uris: Vec<String> = hidden.iter().map(|file| format!("/{}", file)).collect();
    uris.extend(["/%2eenv", "/.git/", "/shop/..%2f.env", "//.env"].map(String::from));
    for uri in uris {
        let (status, body) = get(server.addr, &uri).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}", uri);
        assert!(!body.contains(SECRET), "{} leaked a hidden file", uri);
    }

    let (status, body) = get(server.addr, "/.well-known/acme-challenge/token").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "proof");
    Ok(())
}

#[tokio::test]
async fn php_source_is_not_sent() -> Result<()> {
    let server = TestServer::start().await?;

    // PHP is off in this server, so none of these can run either.
    for name in ["a.php", "a.phtml", "a.phps", "a.php5", "a.PHP7"] {
        std::fs::write(server.docroot.path().join(name), SECRET)?;
        let (status, body) = get(server.addr, &format!("/{}", name)).await?;
        assert_ne!(status, StatusCode::OK, "{}", name);
        assert!(!body.contains(SECRET), "{} was sent as source", name);
    }
    Ok(())
}

async fn get(addr: SocketAddr, uri: &str) -> Result<(StatusCode, String)> {
    let connector = HttpConnector::new();
    let client: Client<_, http_body_util::Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build(connector);

    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{}{}", addr, uri))
        .header("Host", "example.test")
        .body(http_body_util::Empty::<Bytes>::new())
        .with_context(|| format!("build request for {}", uri))?;

    let response = client
        .request(request)
        .await
        .with_context(|| format!("request failed for {}", uri))?;

    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .with_context(|| format!("read body for {}", uri))?
        .to_bytes();

    Ok((status, String::from_utf8_lossy(&body).to_string()))
}

/// Percent-encode every path separator, including a leading one, so the raw
/// URI carries `%2F` where the server used to see nothing at all.
fn encode_path(path: &str) -> String {
    path.replace('/', "%2F")
}

/// Turn an absolute path into a `../`-prefixed relative one that would reach it
/// from anywhere below the filesystem root.
fn pathdiff_to_root(path: &str) -> String {
    let depth = path.trim_start_matches('/').matches('/').count() + 8;
    format!("{}{}", "../".repeat(depth), path.trim_start_matches('/'))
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

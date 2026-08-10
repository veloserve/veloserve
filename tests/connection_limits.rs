//! Connection-level limits: `[server] max_connections` and `keepalive_timeout`.
//!
//! These are driven over raw TCP rather than a hyper client, because what is
//! under test is what the server does with a connection that never completes a
//! request — something a well-behaved client will not produce.

use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

/// Keep-alive / header-read budget the test servers run with.
const IDLE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a test waits for the server to act before calling it a failure.
/// Generous relative to `IDLE_TIMEOUT` so a loaded CI runner does not flake.
const PATIENCE: Duration = Duration::from_secs(20);

struct TestServer {
    addr: SocketAddr,
    _docroot: TempDir,
    _config_dir: TempDir,
    child: Child,
}

impl TestServer {
    /// Start a server whose `[server]` section carries `extra_server_config`.
    async fn start(extra_server_config: &str) -> Result<Self> {
        let docroot = tempfile::tempdir().context("create temp docroot")?;
        std::fs::write(
            docroot.path().join("index.html"),
            "<h1>Hello from VeloServe</h1>",
        )
        .context("write index.html")?;

        let addr = reserve_local_addr().context("reserve local port")?;

        let config_dir = tempfile::tempdir().context("create temp config dir")?;
        let config_path = config_dir.path().join("veloserve.toml");
        let config_toml = format!(
            "[server]\nlisten = \"{}\"\nkeepalive_timeout = {}\n{}\n\n[php]\nenable = false\n\n[[virtualhost]]\ndomain = \"*\"\nroot = \"{}\"\nindex = [\"index.html\"]\n",
            addr,
            IDLE_TIMEOUT.as_secs(),
            extra_server_config,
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

        let server = Self {
            addr,
            _docroot: docroot,
            _config_dir: config_dir,
            child,
        };

        server.wait_until_ready().await?;
        Ok(server)
    }

    /// Probe `/health` over a connection that is fully closed afterwards, so
    /// readiness does not itself hold a connection slot.
    async fn wait_until_ready(&self) -> Result<()> {
        for _ in 0..100 {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(self.addr)).await
            {
                let probe = async {
                    stream
                        .write_all(b"GET /health HTTP/1.1\r\nHost: example.test\r\nConnection: close\r\n\r\n")
                        .await?;
                    let mut buf = Vec::new();
                    stream.read_to_end(&mut buf).await?;
                    Ok::<_, std::io::Error>(buf)
                };

                if let Ok(Ok(response)) = timeout(Duration::from_secs(2), probe).await {
                    if response.starts_with(b"HTTP/1.1 200") {
                        // The server releases the slot when its task finishes,
                        // which is just after our side sees EOF.
                        sleep(Duration::from_millis(100)).await;
                        return Ok(());
                    }
                }
            }

            sleep(Duration::from_millis(50)).await;
        }

        bail!("server at {} did not become ready", self.addr)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Open a connection and send a request head that is deliberately never
/// terminated, the way a slowloris client would.
async fn connect_and_dribble(addr: SocketAddr) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(addr).await.context("connect")?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: example.test\r\n")
        .await
        .context("write partial request head")?;
    Ok(stream)
}

/// Read until the peer closes, returning what arrived first.
async fn read_to_close(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    timeout(PATIENCE, stream.read_to_end(&mut buf))
        .await
        .map_err(|_| anyhow::anyhow!("connection still open after {:?}", PATIENCE))?
        .context("read from connection")?;
    Ok(buf)
}

#[tokio::test]
async fn incomplete_request_head_is_timed_out() -> Result<()> {
    let server = TestServer::start("").await?;

    let started = Instant::now();
    let mut stream = connect_and_dribble(server.addr).await?;
    let response = read_to_close(&mut stream).await?;
    let elapsed = started.elapsed();

    // The server may answer 408 before hanging up, or just hang up. Either is
    // an acceptable way to reclaim the connection; what matters is that it did.
    assert!(
        elapsed >= IDLE_TIMEOUT / 2,
        "connection closed after {elapsed:?}, far sooner than the configured {IDLE_TIMEOUT:?} — \
         suspicious enough that the test is probably not measuring the timeout"
    );
    if !response.is_empty() {
        assert!(
            response.starts_with(b"HTTP/1.1 408"),
            "unexpected response to an incomplete request head: {}",
            String::from_utf8_lossy(&response)
        );
    }

    Ok(())
}

#[tokio::test]
async fn idle_keep_alive_connection_is_timed_out() -> Result<()> {
    let server = TestServer::start("").await?;

    let mut stream = TcpStream::connect(server.addr).await.context("connect")?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: example.test\r\n\r\n")
        .await
        .context("write request")?;

    // Consume the first response, then go idle without sending anything more.
    let mut buf = [0u8; 4096];
    let n = timeout(PATIENCE, stream.read(&mut buf))
        .await
        .map_err(|_| anyhow::anyhow!("no response within {PATIENCE:?}"))?
        .context("read response")?;
    assert!(
        buf[..n].starts_with(b"HTTP/1.1 200"),
        "unexpected first response: {}",
        String::from_utf8_lossy(&buf[..n])
    );

    // The header-read timer has to re-arm for the next request head, otherwise
    // an idle keep-alive connection holds its slot forever.
    read_to_close(&mut stream).await?;

    Ok(())
}

#[tokio::test]
async fn max_connections_bounds_concurrent_connections() -> Result<()> {
    let server = TestServer::start("max_connections = 1").await?;

    // Occupy the only slot with a connection that will never finish its head.
    let mut hog = connect_and_dribble(server.addr).await?;
    sleep(Duration::from_millis(200)).await;

    // A second client connects at the TCP level (the kernel backlog accepts
    // it), but must not be served until the first connection's slot is freed.
    let started = Instant::now();
    let mut second = TcpStream::connect(server.addr).await.context("connect")?;
    second
        .write_all(b"GET / HTTP/1.1\r\nHost: example.test\r\nConnection: close\r\n\r\n")
        .await
        .context("write request")?;

    let mut buf = [0u8; 4096];
    let n = timeout(PATIENCE, second.read(&mut buf))
        .await
        .map_err(|_| anyhow::anyhow!("second connection never served within {PATIENCE:?}"))?
        .context("read response")?;
    let elapsed = started.elapsed();

    assert!(
        buf[..n].starts_with(b"HTTP/1.1 200"),
        "unexpected response on the second connection: {}",
        String::from_utf8_lossy(&buf[..n])
    );
    assert!(
        elapsed >= IDLE_TIMEOUT / 2,
        "second connection was served after {elapsed:?}, so the {IDLE_TIMEOUT:?} wait for the \
         first connection's slot did not happen — max_connections is not being enforced"
    );

    let _ = hog.shutdown().await;
    Ok(())
}

/// Bind an ephemeral port, then release it so the server can claim it.
fn reserve_local_addr() -> Result<SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind ephemeral port")?;
    let addr = listener.local_addr().context("read local addr")?;
    drop(listener);
    Ok(addr)
}

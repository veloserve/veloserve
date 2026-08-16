//! HTTP Server module
//!
//! Core HTTP/1.1 and HTTP/2 server implementation using Hyper and Tokio.

mod cache_warmer;
mod handler;
mod router;
mod static_files;
pub mod tls;

pub use cache_warmer::{CacheWarmer, WarmRequestPayload};
pub use handler::RequestHandler;
pub use router::Router;
pub use static_files::StaticFileHandler;

use crate::cache::CacheManager;
use crate::config::Config;
use crate::php::PhpPool;

use anyhow::Result;
use bytes::Bytes;
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info};

/// VeloServe HTTP Server
pub struct Server {
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
}

impl Server {
    /// Create a new server instance
    pub fn new(config: Config) -> Self {
        let config = Arc::new(config);
        let cache = Arc::new(CacheManager::new(&config.cache));
        let warmer = CacheWarmer::new(config.clone());
        let php_pool = Arc::new(PhpPool::new(&config.php));

        Self {
            config,
            cache,
            warmer,
            php_pool,
        }
    }

    /// Run the server (HTTP + optional HTTPS)
    pub async fn run(&self) -> Result<()> {
        let addr: SocketAddr = self.config.server.listen.parse()?;

        info!("Starting VeloServe on {}", addr);

        if self.config.php.enable {
            info!(
                "Starting PHP worker pool with {} workers",
                self.config.php.workers
            );
            self.php_pool.start().await?;
        }
        self.warmer.start();

        let http_listener = TcpListener::bind(addr).await?;
        info!("Server listening on http://{}", addr);

        // Start HTTPS listener if configured and certs are available
        let tls_handle = if tls::can_enable_tls(&self.config) {
            let ssl_addr: SocketAddr = self
                .config
                .server
                .listen_ssl
                .as_deref()
                .unwrap_or("0.0.0.0:443")
                .parse()?;

            match tls::build_tls_config(&self.config) {
                Ok(tls_config) => {
                    let tls_acceptor = TlsAcceptor::from(Arc::new(tls_config));
                    let tls_listener = TcpListener::bind(ssl_addr).await?;
                    info!("Server listening on https://{}", ssl_addr);

                    let config = self.config.clone();
                    let cache = self.cache.clone();
                    let warmer = self.warmer.clone();
                    let php_pool = self.php_pool.clone();

                    Some(tokio::spawn(async move {
                        Self::accept_tls_loop(
                            tls_listener,
                            tls_acceptor,
                            config,
                            cache,
                            warmer,
                            php_pool,
                        )
                        .await;
                    }))
                }
                Err(e) => {
                    error!("Failed to configure TLS, HTTPS disabled: {}", e);
                    None
                }
            }
        } else {
            None
        };

        // HTTP accept loop (runs forever)
        self.accept_http_loop(http_listener).await;

        if let Some(h) = tls_handle {
            h.abort();
        }
        Ok(())
    }

    async fn accept_http_loop(&self, listener: TcpListener) {
        loop {
            let (stream, remote_addr) = match listener.accept().await {
                Ok(conn) => conn,
                Err(e) => {
                    error!("HTTP accept error: {}", e);
                    continue;
                }
            };
            debug!("Accepted HTTP connection from {}", remote_addr);

            let config = self.config.clone();
            let cache = self.cache.clone();
            let warmer = self.warmer.clone();
            let php_pool = self.php_pool.clone();

            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let config = config.clone();
                    let cache = cache.clone();
                    let warmer = warmer.clone();
                    let php_pool = php_pool.clone();
                    async move {
                        handle_request(req, remote_addr, config, cache, warmer, php_pool, false)
                            .await
                    }
                });

                let conn = http1::Builder::new()
                    .keep_alive(true)
                    .serve_connection(io, service);

                if let Err(e) = conn.await {
                    if !is_connection_closed_error(&e) {
                        error!("Connection error: {}", e);
                    }
                }
            });
        }
    }

    async fn accept_tls_loop(
        listener: TcpListener,
        acceptor: TlsAcceptor,
        config: Arc<Config>,
        cache: Arc<CacheManager>,
        warmer: Arc<CacheWarmer>,
        php_pool: Arc<PhpPool>,
    ) {
        loop {
            let (stream, remote_addr) = match listener.accept().await {
                Ok(conn) => conn,
                Err(e) => {
                    error!("HTTPS accept error: {}", e);
                    continue;
                }
            };

            let acceptor = acceptor.clone();
            let config = config.clone();
            let cache = cache.clone();
            let warmer = warmer.clone();
            let php_pool = php_pool.clone();

            tokio::spawn(async move {
                let tls_stream = match acceptor.accept(stream).await {
                    Ok(s) => s,
                    Err(e) => {
                        debug!("TLS handshake failed from {}: {}", remote_addr, e);
                        return;
                    }
                };

                // rustls records what ALPN settled on during the handshake. The
                // stream is moved into TokioIo below, so read it first.
                let protocol =
                    NegotiatedProtocol::from_alpn(tls_stream.get_ref().1.alpn_protocol());
                debug!(
                    "TLS connection from {} negotiated {:?}",
                    remote_addr, protocol
                );

                let io = TokioIo::new(tls_stream);
                let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let config = config.clone();
                    let cache = cache.clone();
                    let warmer = warmer.clone();
                    let php_pool = php_pool.clone();
                    async move {
                        handle_request(req, remote_addr, config, cache, warmer, php_pool, true)
                            .await
                    }
                });

                let served = match protocol {
                    NegotiatedProtocol::Http2 => {
                        http2::Builder::new(TokioExecutor)
                            .max_concurrent_streams(MAX_CONCURRENT_STREAMS)
                            .serve_connection(io, service)
                            .await
                    }
                    NegotiatedProtocol::Http1 => {
                        http1::Builder::new()
                            .keep_alive(true)
                            .serve_connection(io, service)
                            .await
                    }
                };

                if let Err(e) = served {
                    if !is_connection_closed_error(&e) {
                        error!("TLS connection error: {}", e);
                    }
                }
            });
        }
    }
}

/// Concurrent HTTP/2 streams allowed on a single connection.
///
/// One HTTP/2 connection can multiplex many requests, so without a cap a single
/// client can open as many in-flight requests as it likes on one socket, which
/// no connection-level limit would see. This matches hyper's current default,
/// but hyper documents that default as unstable and asks callers to set their
/// own — so it is pinned here rather than inherited.
const MAX_CONCURRENT_STREAMS: u32 = 200;

/// The HTTP version to serve on a TLS connection, decided by ALPN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NegotiatedProtocol {
    Http1,
    Http2,
}

impl NegotiatedProtocol {
    /// Map the ALPN protocol rustls negotiated onto a served HTTP version.
    ///
    /// Anything other than an explicit `h2` is served as HTTP/1.1, including the
    /// `None` a client that sent no ALPN extension produces.
    fn from_alpn(alpn: Option<&[u8]>) -> Self {
        match alpn {
            Some(b"h2") => Self::Http2,
            _ => Self::Http1,
        }
    }
}

/// Whether an I/O error is an ordinary peer disconnect.
fn is_closed_io_kind(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
    )
}

/// Check if error is just a closed connection (not worth logging)
fn is_connection_closed_error(e: &hyper::Error) -> bool {
    if e.is_incomplete_message() {
        return true;
    }
    if let Some(source) = e.source() {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            return is_closed_io_kind(io_err);
        }
        // HTTP/2 errors reach us as an `h2::Error`, which has an empty
        // `std::error::Error` impl — its `source()` is always `None`, so the
        // io error underneath is only reachable via `get_io`. Without this,
        // every h2 client that hangs up logs at error level.
        if let Some(h2_err) = source.downcast_ref::<h2::Error>() {
            if let Some(io_err) = h2_err.get_io() {
                return is_closed_io_kind(io_err);
            }
            // A peer closing down cleanly sends GOAWAY/RST_STREAM with NO_ERROR
            // or CANCEL. That is a normal end of connection, not a server fault.
            return matches!(
                h2_err.reason(),
                Some(h2::Reason::NO_ERROR) | Some(h2::Reason::CANCEL)
            );
        }
    }
    false
}

/// Handle incoming HTTP request
async fn handle_request(
    req: Request<hyper::body::Incoming>,
    remote_addr: SocketAddr,
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
    _is_https: bool,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let start = std::time::Instant::now();

    debug!("{} {} from {}", method, uri, remote_addr);

    // Create request handler
    let handler = RequestHandler::new(config, cache, warmer, php_pool);

    // Handle the request
    let response = match handler.handle(req).await {
        Ok(resp) => resp,
        Err(e) => {
            error!("Request handling error: {}", e);
            Response::builder()
                .status(500)
                .header("Content-Type", "text/plain")
                .header("Server", crate::SERVER_NAME)
                .body(Full::new(Bytes::from("Internal Server Error")))
                .unwrap()
        }
    };

    let duration = start.elapsed();
    let status = response.status();

    info!(
        "{} {} {} {} {:?}",
        remote_addr,
        method,
        uri,
        status.as_u16(),
        duration
    );

    Ok(response)
}

/// Tokio executor for HTTP/2
#[derive(Clone, Copy)]
struct TokioExecutor;

impl<F> hyper::rt::Executor<F> for TokioExecutor
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        tokio::spawn(fut);
    }
}

use std::error::Error;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h2_alpn_is_served_over_http2() {
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(b"h2")),
            NegotiatedProtocol::Http2
        );
    }

    #[test]
    fn http11_alpn_is_served_over_http1() {
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(b"http/1.1")),
            NegotiatedProtocol::Http1
        );
    }

    #[test]
    fn missing_or_unknown_alpn_falls_back_to_http1() {
        // A client that sends no ALPN extension still gets served, and an
        // unexpected protocol must never be answered with the wrong framing.
        assert_eq!(
            NegotiatedProtocol::from_alpn(None),
            NegotiatedProtocol::Http1
        );
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(b"h3")),
            NegotiatedProtocol::Http1
        );
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(b"")),
            NegotiatedProtocol::Http1
        );
    }

    #[test]
    fn peer_disconnects_are_not_server_errors() {
        use std::io::{Error as IoError, ErrorKind};

        for kind in [
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
        ] {
            assert!(
                is_closed_io_kind(&IoError::new(kind, "peer went away")),
                "{kind:?} is an ordinary disconnect"
            );
        }
    }

    #[test]
    fn real_io_failures_are_still_reported() {
        use std::io::{Error as IoError, ErrorKind};

        assert!(!is_closed_io_kind(&IoError::new(
            ErrorKind::PermissionDenied,
            "boom"
        )));
        assert!(!is_closed_io_kind(&IoError::new(
            ErrorKind::InvalidData,
            "boom"
        )));
    }

    #[test]
    fn every_advertised_protocol_maps_to_its_own_version() {
        // Guards the pairing between what tls::ALPN_PROTOCOLS offers and what
        // this loop can actually dispatch.
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(tls::ALPN_PROTOCOLS[0])),
            NegotiatedProtocol::Http2
        );
        assert_eq!(
            NegotiatedProtocol::from_alpn(Some(tls::ALPN_PROTOCOLS[1])),
            NegotiatedProtocol::Http1
        );
    }
}

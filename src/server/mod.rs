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
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};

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

                let conn = http1::Builder::new()
                    .keep_alive(true)
                    .serve_connection(io, service);

                if let Err(e) = conn.await {
                    if !is_connection_closed_error(&e) {
                        error!("TLS connection error: {}", e);
                    }
                }
            });
        }
    }

    /// Run the server with HTTP/2 support (requires TLS)
    #[allow(dead_code)]
    pub async fn run_h2(&self, listener: TcpListener) -> Result<()> {
        info!("Starting HTTP/2 server");

        loop {
            let (stream, remote_addr) = listener.accept().await?;
            debug!("Accepted HTTP/2 connection from {}", remote_addr);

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
                        handle_request(req, remote_addr, config, cache, warmer, php_pool, true)
                            .await
                    }
                });

                let conn = http2::Builder::new(TokioExecutor).serve_connection(io, service);

                if let Err(e) = conn.await {
                    error!("HTTP/2 connection error: {}", e);
                }
            });
        }
    }
}

/// Bound on how long a single request may take to produce a response: reading
/// the request body, cache lookups, filesystem work, and PHP execution.
///
/// `request_timeout = 0` disables it, restoring the previous behaviour of
/// letting a request run for as long as it likes.
fn request_timeout(config: &Config) -> Option<Duration> {
    match config.server.request_timeout {
        0 => None,
        secs => Some(Duration::from_secs(secs)),
    }
}

/// Response sent when a request exceeds `[server] request_timeout`.
///
/// Built without `Response::builder()` so there is no fallible step, and so no
/// `unwrap()`, on a path that only runs when something has already gone wrong.
fn gateway_timeout() -> Response<Full<Bytes>> {
    let body = r#"<!DOCTYPE html>
<html>
<head><title>504 Gateway Timeout</title></head>
<body>
<h1>504 Gateway Timeout</h1>
<p>The server took too long to process this request.</p>
<hr>
<p><em>VeloServe</em></p>
</body>
</html>"#;

    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *response.status_mut() = StatusCode::GATEWAY_TIMEOUT;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert("Server", HeaderValue::from_static(crate::SERVER_NAME));
    response
}

/// Check if error is just a closed connection (not worth logging)
fn is_connection_closed_error(e: &hyper::Error) -> bool {
    if e.is_incomplete_message() {
        return true;
    }
    if let Some(source) = e.source() {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            return matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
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
    let limit = request_timeout(&config);
    let handler = RequestHandler::new(config, cache, warmer, php_pool);

    // Handle the request, bounded by `[server] request_timeout`
    let handled = match limit {
        Some(limit) => match tokio::time::timeout(limit, handler.handle(req)).await {
            Ok(handled) => handled,
            Err(_) => {
                warn!(
                    "{} {} from {} timed out after {}s",
                    method,
                    uri,
                    remote_addr,
                    limit.as_secs()
                );
                Ok(gateway_timeout())
            }
        },
        None => handler.handle(req).await,
    };

    let response = match handled {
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

    fn config_with_request_timeout(secs: u64) -> Config {
        let mut config = Config::default();
        config.server.request_timeout = secs;
        config
    }

    #[test]
    fn request_timeout_uses_the_configured_seconds() {
        let config = config_with_request_timeout(30);
        assert_eq!(request_timeout(&config), Some(Duration::from_secs(30)));
    }

    #[test]
    fn request_timeout_defaults_to_sixty_seconds() {
        let config = Config::default();
        assert_eq!(request_timeout(&config), Some(Duration::from_secs(60)));
    }

    #[test]
    fn request_timeout_of_zero_disables_the_bound() {
        let config = config_with_request_timeout(0);
        assert_eq!(request_timeout(&config), None);
    }

    #[test]
    fn gateway_timeout_is_a_504_with_the_server_header() {
        let response = gateway_timeout();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(
            response.headers().get("Server").map(|v| v.as_bytes()),
            Some(crate::SERVER_NAME.as_bytes())
        );
    }
}

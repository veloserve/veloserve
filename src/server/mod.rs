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
use crate::php::{ConnectionInfo, PhpPool};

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

        if self.config.api.is_enabled() {
            info!("Control API enabled on /api/v1/* (bearer token required)");
        } else {
            warn!(
                "Control API disabled: /api/v1/* will refuse every request until \
                 [api] tokens is set in veloserve.toml or {} is exported",
                crate::config::API_TOKEN_ENV_VAR
            );
        }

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
    is_https: bool,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let start = std::time::Instant::now();

    debug!("{} {} from {}", method, uri, remote_addr);

    // Create request handler
    let conn = ConnectionInfo::new(remote_addr, is_https);
    let handler = RequestHandler::new(config, cache, warmer, php_pool, conn);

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

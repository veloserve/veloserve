//! HTTP Server module
//!
//! Core HTTP/1.1 and HTTP/2 server implementation using Hyper and Tokio.

mod cache_warmer;
mod handler;
mod http2_conn;
mod listener;
mod metrics;
mod router;
mod static_files;
pub mod tls;

pub use cache_warmer::{CacheWarmer, WarmRequestPayload};
pub use handler::RequestHandler;
pub use metrics::{ServerMetrics, SERVER_METRICS};
pub use router::Router;
pub use static_files::StaticFileHandler;

use crate::cache::CacheManager;
use crate::config::{Config, ListenAddr};
use crate::php::{ConnectionInfo, PhpPool};

use anyhow::{Context, Result};
use bytes::Bytes;
use futures::future::{join_all, BoxFuture};
use http_body_util::Full;
use hyper::header::{HeaderValue, CONTENT_TYPE, COOKIE, HOST};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioIo, TokioTimer};
use listener::Accept;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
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
        info!(
            "Starting VeloServe on {}",
            self.config.server.listen_display()
        );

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

        // One budget shared by the HTTP and HTTPS listeners: `max_connections`
        // is a limit on the server, not on a single listener.
        let limiter = Arc::new(Semaphore::new(self.config.server.max_connections));
        info!(
            "Connection limit: {} concurrent, idle timeout: {}",
            self.config.server.max_connections,
            match idle_timeout(&self.config) {
                Some(d) => format!("{}s", d.as_secs()),
                None => "disabled".to_string(),
            }
        );

        let mut http_loops: Vec<BoxFuture<'_, ()>> = Vec::new();
        for addr in &self.config.server.listen {
            let failed = || format!("cannot listen on {addr}");
            match addr {
                ListenAddr::Tcp(tcp) => {
                    let listener = TcpListener::bind(tcp).await.with_context(failed)?;
                    info!("Server listening on http://{}", tcp);
                    http_loops.push(Box::pin(self.accept_http_loop(listener, limiter.clone())));
                }
                #[cfg(unix)]
                ListenAddr::Unix(path) => {
                    let mode = self
                        .config
                        .server
                        .unix_socket_mode_bits()
                        .context("invalid unix_socket_mode")?;
                    let listener = listener::bind_unix(path, mode).await.with_context(failed)?;
                    info!("Server listening on {} (mode {:04o})", addr, mode);
                    http_loops.push(Box::pin(self.accept_http_loop(listener, limiter.clone())));
                }
                #[cfg(not(unix))]
                ListenAddr::Unix(_) => {
                    anyhow::bail!("{}: not supported on this platform", failed())
                }
            }
        }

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
                    let limiter = limiter.clone();

                    Some(tokio::spawn(async move {
                        Self::accept_tls_loop(
                            tls_listener,
                            tls_acceptor,
                            config,
                            cache,
                            warmer,
                            php_pool,
                            limiter,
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

        // HTTP accept loops (run forever)
        join_all(http_loops).await;

        if let Some(h) = tls_handle {
            h.abort();
        }
        Ok(())
    }

    async fn accept_http_loop<L: Accept>(&self, listener: L, limiter: Arc<Semaphore>) {
        loop {
            // Take the permit before accepting. At the limit we stop pulling
            // sockets off the accept queue, so excess connections cost us
            // nothing and back up in the kernel instead of piling up as tasks
            // and file descriptors we have no budget to serve.
            //
            // The consequence is that each accept loop holds one permit while
            // parked here, so a listener reserves a slot before it has a
            // connection to put in it. Irrelevant at any realistic limit, but
            // it means `max_connections` should exceed the listener count.
            let permit = match limiter.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => {
                    warn!("Connection limiter closed, stopping HTTP accept loop");
                    return;
                }
            };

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
                // Held for the lifetime of the connection; released on drop.
                let _permit = permit;

                serve_connection(
                    TokioIo::new(stream),
                    remote_addr,
                    config,
                    cache,
                    warmer,
                    php_pool,
                    false,
                )
                .await;
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn accept_tls_loop(
        listener: TcpListener,
        acceptor: TlsAcceptor,
        config: Arc<Config>,
        cache: Arc<CacheManager>,
        warmer: Arc<CacheWarmer>,
        php_pool: Arc<PhpPool>,
        limiter: Arc<Semaphore>,
    ) {
        loop {
            let permit = match limiter.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => {
                    warn!("Connection limiter closed, stopping HTTPS accept loop");
                    return;
                }
            };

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
                let _permit = permit;

                // A stalled handshake never reaches hyper, so it needs its own
                // bound or a client can hold a permit open indefinitely.
                let handshake = acceptor.accept(stream);
                let tls_stream = match idle_timeout(&config) {
                    Some(limit) => match tokio::time::timeout(limit, handshake).await {
                        Ok(Ok(s)) => s,
                        Ok(Err(e)) => {
                            debug!("TLS handshake failed from {}: {}", remote_addr, e);
                            return;
                        }
                        Err(_) => {
                            debug!(
                                "TLS handshake from {} timed out after {}s",
                                remote_addr,
                                limit.as_secs()
                            );
                            return;
                        }
                    },
                    None => match handshake.await {
                        Ok(s) => s,
                        Err(e) => {
                            debug!("TLS handshake failed from {}: {}", remote_addr, e);
                            return;
                        }
                    },
                };

                // Anything but an explicit `h2`, including no ALPN at all, is
                // served as HTTP/1.1.
                let is_h2 = tls_stream.get_ref().1.alpn_protocol() == Some(b"h2");
                let io = TokioIo::new(tls_stream);
                if is_h2 {
                    http2_conn::serve(io, remote_addr, config, cache, warmer, php_pool).await;
                } else {
                    serve_connection(io, remote_addr, config, cache, warmer, php_pool, true).await;
                }
            });
        }
    }
}

/// Bound on how long a connection may occupy a slot without a request in
/// flight: the TLS handshake, and reading each request head — which includes
/// the idle wait between keep-alive requests.
///
/// `keepalive_timeout = 0` disables it and restores the previous unbounded
/// behaviour.
fn idle_timeout(config: &Config) -> Option<Duration> {
    match config.server.keepalive_timeout {
        0 => None,
        secs => Some(Duration::from_secs(secs)),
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

/// Serve one accepted HTTP/1.1 connection to completion.
///
/// Shared by the HTTP and HTTPS accept loops so the two cannot drift apart on
/// timeout configuration.
async fn serve_connection<I>(
    io: TokioIo<I>,
    remote_addr: SocketAddr,
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
    is_https: bool,
) where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let idle = idle_timeout(&config);

    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
        let config = config.clone();
        let cache = cache.clone();
        let warmer = warmer.clone();
        let php_pool = php_pool.clone();
        async move { handle_request(req, remote_addr, config, cache, warmer, php_pool, is_https).await }
    });

    let mut builder = http1::Builder::new();
    builder.keep_alive(true);
    if let Some(limit) = idle {
        // hyper only enforces a header read timeout when a timer is installed,
        // so the two have to be set together.
        builder.timer(TokioTimer::new()).header_read_timeout(limit);
    }

    if let Err(e) = builder.serve_connection(io, service).await {
        if is_benign_connection_error(&e) {
            debug!("Connection from {} closed: {}", remote_addr, e);
        } else {
            error!("Connection error from {}: {}", remote_addr, e);
        }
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

/// Check if an error is a client going away or timing out, rather than a fault
/// worth logging at error level.
fn is_benign_connection_error(e: &hyper::Error) -> bool {
    if e.is_incomplete_message() || e.is_timeout() {
        return true;
    }
    if let Some(source) = e.source() {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            return is_disconnect(io_err);
        }
        // `h2::Error::source()` is always `None`, so the io error underneath is
        // only reachable through `get_io`.
        if let Some(h2_err) = source.downcast_ref::<h2::Error>() {
            return match h2_err.get_io() {
                Some(io_err) => is_disconnect(io_err),
                None => matches!(
                    h2_err.reason(),
                    Some(h2::Reason::NO_ERROR) | Some(h2::Reason::CANCEL)
                ),
            };
        }
    }
    false
}

/// Whether an I/O error is an ordinary peer disconnect. `UnexpectedEof` is how
/// rustls reports a peer that closed the socket without a TLS `close_notify`.
fn is_disconnect(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
    )
}

/// Give every request the shape the rest of the server expects: the target host
/// in `Host`, an origin-form URI, and a single `Cookie` header.
///
/// HTTP/2 carries the host in `:authority`, which hyper puts in the URI and not
/// in `Host`. Virtual host routing, cache keys and the PHP environment all read
/// `Host`, so without this every HTTP/2 request would be treated as one for
/// `localhost`. HTTP/2 clients may also split `Cookie` into several headers,
/// which must be joined before use (RFC 9113 section 8.2.3).
fn normalize_request<B>(req: &mut Request<B>) {
    if req.method() != Method::CONNECT {
        if let Some(authority) = req.uri().authority() {
            // Drop any userinfo. The authority overrides a `Host` header that
            // disagrees with it (RFC 9112 section 3.2.2).
            let host = authority.as_str().rsplit('@').next().unwrap_or_default();
            if let Ok(host) = HeaderValue::from_str(host) {
                req.headers_mut().insert(HOST, host);
            }
            let origin_form = req
                .uri()
                .path_and_query()
                .cloned()
                .map(Uri::from)
                .unwrap_or_else(|| Uri::from_static("/"));
            *req.uri_mut() = origin_form;
        }
    }

    let cookies: Vec<&[u8]> = req
        .headers()
        .get_all(COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if cookies.len() > 1 {
        if let Ok(joined) = HeaderValue::from_bytes(&cookies.join(&b"; "[..])) {
            req.headers_mut().insert(COOKIE, joined);
        }
    }
}

/// Handle incoming HTTP request
async fn handle_request(
    mut req: Request<hyper::body::Incoming>,
    remote_addr: SocketAddr,
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
    is_https: bool,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    normalize_request(&mut req);

    let method = req.method().clone();
    let uri = req.uri().clone();
    let start = std::time::Instant::now();

    debug!("{} {} from {}", method, uri, remote_addr);

    // Create request handler
    let limit = request_timeout(&config);
    let conn = ConnectionInfo::new(remote_addr, is_https);
    let handler = RequestHandler::new(config, cache, warmer, php_pool, conn);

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

    fn normalized(uri: &str, headers: &[(&str, &str)]) -> Request<()> {
        let mut builder = Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let mut req = builder.body(()).unwrap();
        normalize_request(&mut req);
        req
    }

    #[test]
    fn authority_becomes_the_host_header() {
        let req = normalized("https://shop.test:8443/cart?id=1", &[]);
        assert_eq!(req.headers()["host"], "shop.test:8443");
        assert_eq!(req.uri().to_string(), "/cart?id=1");
    }

    #[test]
    fn authority_overrides_a_conflicting_host_header() {
        let req = normalized("https://user@a.test/", &[("host", "b.test")]);
        let hosts: Vec<_> = req.headers().get_all("host").iter().collect();
        assert_eq!(hosts, ["a.test"]);
    }

    #[test]
    fn origin_form_requests_are_untouched() {
        let req = normalized("/a?b=c", &[("host", "a.test"), ("cookie", "x=1")]);
        assert_eq!(req.uri().to_string(), "/a?b=c");
        assert_eq!(req.headers()["host"], "a.test");
        assert_eq!(req.headers()["cookie"], "x=1");
    }

    #[test]
    fn split_cookies_are_joined() {
        let req = normalized("/", &[("cookie", "a=1"), ("cookie", "PHPSESSID=2")]);
        let cookies: Vec<_> = req.headers().get_all("cookie").iter().collect();
        assert_eq!(cookies, ["a=1; PHPSESSID=2"]);
    }

    #[test]
    fn only_disconnects_are_benign_io_errors() {
        use std::io::{Error, ErrorKind};
        assert!(is_disconnect(&Error::from(ErrorKind::ConnectionReset)));
        assert!(is_disconnect(&Error::from(ErrorKind::UnexpectedEof)));
        assert!(!is_disconnect(&Error::from(ErrorKind::PermissionDenied)));
    }
}

//! HTTP Request Handler
//!
//! Handles incoming HTTP requests similar to Nginx/Apache/LiteSpeed.
//! Supports static files, PHP processing, and URL rewriting.

use crate::cache::{
    build_page_cache_key, build_page_cache_key_scoped, build_page_cache_key_with_vary,
    CacheManager, CachedResponse, PageOrigin,
};
use crate::config::Config;
use crate::php::sapi::PhpResponse;
use crate::php::{ConnectionInfo, PhpPool};
use crate::server::cache_warmer::{CacheWarmer, WarmRequestPayload};
use crate::server::metrics::SERVER_METRICS;
use crate::server::static_files::StaticFileHandler;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use dashmap::DashMap;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::header::{
    HeaderName, AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE,
    LOCATION, SET_COOKIE, VARY, WWW_AUTHENTICATE,
};
use hyper::http::{HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

/// Request handler for VeloServe
///
/// Implements request handling similar to traditional web servers:
/// - Static file serving with proper MIME types
/// - PHP script execution with PATH_INFO support
/// - Directory index handling
/// - Try-files pattern for clean URLs
pub struct RequestHandler {
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
    static_handler: StaticFileHandler,
    /// Connection the request being handled arrived on
    conn: ConnectionInfo,
}

/// Result of resolving a PHP script path
#[derive(Debug)]
struct PhpPathInfo {
    /// The actual PHP script file path
    script_filename: PathBuf,
    /// The script name (URI path to the script)
    script_name: String,
    /// Additional path info after the script
    path_info: String,
}

#[derive(Debug, Clone)]
struct CacheContext {
    key: String,
    domain: String,
    path: String,
    ttl: Duration,
    /// Request headers that are part of `key`, in lowercase.
    vary: Vec<String>,
    origin: PageOrigin,
}

/// Marks a response VeloServe generated itself, so a virtual host's custom
/// error page may replace it. Responses coming back from an application never
/// carry it, so their bodies are left alone.
const INTERNAL_ERROR_MARKER: &str = "x-veloserve-internal-error";

/// Upper bound on a custom error page read from disk.
const MAX_ERROR_PAGE_BYTES: u64 = 1024 * 1024;

const INVALIDATION_DEDUPE_WINDOW_SECS: u64 = 15;
const INVALIDATION_RATE_WINDOW_SECS: u64 = 60;
const INVALIDATION_RATE_LIMIT: usize = 120;
const INVALIDATION_MAX_TARGETS: usize = 128;
const INVALIDATION_MAX_GROUPS: usize = 32;
const INVALIDATION_MAX_TAGS_PER_GROUP: usize = 64;

/// Response headers that must not be stored alongside a cached body: hop-by-hop
/// headers (RFC 9110 7.6.1), headers describing the transfer rather than the
/// representation, and the ones `cached_response` regenerates for every reply.
///
/// Names are compared against `HeaderName::as_str()`, which is always lowercase.
const UNCACHEABLE_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    // Recomputed from the stored body, and zeroed for HEAD.
    "content-length",
    // Stored as the entry's own content type.
    "content-type",
    // A cached body is served to every client, so a session cookie must never
    // ride along. `finalize_response` already refuses to cache these responses;
    // this keeps that true if the caching predicate is ever loosened.
    "set-cookie",
    // Regenerated per response.
    "server",
    "x-powered-by",
    "x-cache",
    // Per-response freshness, meaningless once replayed from cache.
    "age",
    "date",
];

/// Response headers a PHP script may not set: VeloServe frames the message
/// itself (RFC 9110 7.6.1) and sends its own `Server`. Everything else is the
/// application's business and reaches the client.
///
/// Names are compared against `HeaderName::as_str()`, which is always lowercase.
const PHP_HEADERS_NOT_FORWARDED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    // Derived from the body that is actually sent.
    "content-length",
    "server",
    // A script must not be able to have its own error body swapped for the
    // virtual host's page.
    INTERNAL_ERROR_MARKER,
];

static INVALIDATION_GUARD: Lazy<InvalidationGuard> = Lazy::new(InvalidationGuard::default);

#[derive(Default)]
struct InvalidationGuard {
    dedupe: DashMap<String, u64>,
    recent_requests: Mutex<VecDeque<u64>>,
}

enum InvalidationGuardResult {
    Accepted { deduped: bool },
    RateLimited,
}

/// Why a request body was not read in full.
enum BodyLimitError {
    /// The body is larger than `[server] max_body_size`.
    TooLarge,
    /// The body could not be read off the connection.
    Read(anyhow::Error),
}

impl InvalidationGuard {
    fn evaluate(&self, dedupe_key: &str) -> InvalidationGuardResult {
        let now = now_epoch_secs();

        {
            let mut requests = self.recent_requests.lock();
            while let Some(oldest) = requests.front().copied() {
                if now.saturating_sub(oldest) >= INVALIDATION_RATE_WINDOW_SECS {
                    requests.pop_front();
                } else {
                    break;
                }
            }
            if requests.len() >= INVALIDATION_RATE_LIMIT {
                return InvalidationGuardResult::RateLimited;
            }
            requests.push_back(now);
        }

        self.dedupe
            .retain(|_, ts| now.saturating_sub(*ts) <= INVALIDATION_DEDUPE_WINDOW_SECS);

        let deduped = self
            .dedupe
            .get(dedupe_key)
            .map(|ts| now.saturating_sub(*ts) <= INVALIDATION_DEDUPE_WINDOW_SECS)
            .unwrap_or(false);
        self.dedupe.insert(dedupe_key.to_string(), now);

        InvalidationGuardResult::Accepted { deduped }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum InvalidationScope {
    Url,
    Tag,
    TagGroup,
}

impl InvalidationScope {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::Tag => "tag",
            Self::TagGroup => "tag_group",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvalidationGroup {
    name: String,
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvalidationRequest {
    scope: InvalidationScope,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    groups: Vec<InvalidationGroup>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

impl RequestHandler {
    /// Create a new request handler
    pub fn new(
        config: Arc<Config>,
        cache: Arc<CacheManager>,
        warmer: Arc<CacheWarmer>,
        php_pool: Arc<PhpPool>,
        conn: ConnectionInfo,
    ) -> Self {
        let static_handler = StaticFileHandler::new();

        Self {
            config,
            cache,
            warmer,
            php_pool,
            static_handler,
            conn,
        }
    }

    /// Handle an incoming request
    ///
    /// Request processing order (similar to Nginx/Apache):
    /// 1. Internal endpoints (health, API)
    /// 2. Check if exact file exists
    /// 3. If directory, try index files
    /// 4. If PHP file, execute with PATH_INFO
    /// 5. Try files pattern for clean URLs
    /// 6. Return 404
    pub async fn handle(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        SERVER_METRICS.record_request();

        let path = req.uri().path().to_string();

        // Health check endpoint (internal)
        if path == "/health" || path == "/healthz" {
            return self.health_check();
        }

        // API endpoints (internal)
        if path.starts_with("/api/v1/") {
            let mut response = self.handle_api(req).await?;
            response.headers_mut().remove(INTERNAL_ERROR_MARKER);
            return Ok(response);
        }

        // Find the virtual host and document root
        let (doc_root, vhost) = self.find_vhost(&req);
        debug!("Document root: {:?}, path: {}", doc_root, path);

        let response = self.handle_site_request(req, &doc_root, vhost).await?;

        Ok(self.apply_error_page(response, &doc_root, vhost).await)
    }

    /// Serve a request against a virtual host's document root.
    async fn handle_site_request(
        &self,
        req: Request<hyper::body::Incoming>,
        doc_root: &Path,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> Result<Response<Full<Bytes>>> {
        let method = req.method().clone();
        let path = req.uri().path().to_string();

        let mut cache_context = self.cache_context(&req, &path, vhost);
        if let Some(context) = &cache_context {
            if let Some(cached) = self.cache.get_with_metadata(&context.key).await {
                return self.cached_response(&method, &cached);
            }
        }
        // Remembers the file a page comes from, so that the cache notices changes.
        let mut made_from = |file: &Path, mut preferred: Vec<PathBuf>| {
            if let Some(context) = &mut cache_context {
                preferred.retain(|path| !path.exists());
                context.origin = context.origin.from_files(file, preferred);
            }
        };

        // Get index files from vhost config or use defaults
        let index_files = vhost.map(|v| v.index.clone()).unwrap_or_else(|| {
            vec![
                "index.php".to_string(),
                "index.html".to_string(),
                "index.htm".to_string(),
            ]
        });

        // Read the request body for POST/PUT requests
        // We need to consume the body before we can use the request further
        let (parts, incoming_body) = req.into_parts();

        let body = if method == Method::POST || method == Method::PUT {
            match self.read_body_limited(&parts.headers, incoming_body).await {
                Ok(collected) => collected.to_vec(),
                Err(BodyLimitError::TooLarge) => {
                    warn!(
                        "Rejected {} {}: request body exceeds max_body_size ({} bytes)",
                        method,
                        path,
                        self.config.server.max_body_size_bytes()
                    );
                    return self.payload_too_large();
                }
                Err(BodyLimitError::Read(e)) => {
                    warn!("Failed to read request body: {}", e);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        // Create a reference-like wrapper with the request parts for PHP execution
        let req_parts = &parts;

        // === NGINX/APACHE-STYLE REQUEST PROCESSING ===

        // Step 1: Try the exact URI as a file
        let Some(file_path) = self.resolve_path(doc_root, &path) else {
            let response = self.forbidden("Path is outside the document root")?;
            return self
                .finalize_response(response, cache_context.as_ref(), &method)
                .await;
        };

        // A hidden file is treated as if it did not exist, so the steps below
        // answer with the application's own 404 page where there is one.
        let hidden = is_hidden_path(&normalize_request_path(&path));

        if !hidden && file_path.is_file() {
            // Exact file exists
            if is_unsupported_php_source(&file_path) {
                let response = self.forbidden("PHP source is not served")?;
                return self
                    .finalize_response(response, cache_context.as_ref(), &method)
                    .await;
            }
            made_from(&file_path, Vec::new());
            if self.is_php_file(&file_path) {
                // PHP file - execute it
                let response = self
                    .execute_php(req_parts, doc_root, &file_path, &path, "", body)
                    .await?;
                return self
                    .finalize_response(response, cache_context.as_ref(), &method)
                    .await;
            } else {
                // Static file - serve it
                let response = self.serve_static_parts(req_parts, &file_path).await?;
                return self
                    .finalize_response(response, cache_context.as_ref(), &method)
                    .await;
            }
        }

        // Step 2: If directory, try index files (like DirectoryIndex in Apache)
        if !hidden && file_path.is_dir() {
            for (position, index) in index_files.iter().enumerate() {
                let index_path = file_path.join(index);
                // The directory passed the containment check, but the index
                // file inside it can still be a symlink pointing out of the
                // document root.
                if index_path.is_file() && is_within_doc_root(doc_root, &index_path) {
                    let earlier = index_files[..position].iter();
                    made_from(
                        &index_path,
                        earlier.map(|name| file_path.join(name)).collect(),
                    );
                    let index_uri = format!("{}/{}", path.trim_end_matches('/'), index);

                    if self.is_php_file(&index_path) {
                        let response = self
                            .execute_php(req_parts, doc_root, &index_path, &index_uri, "", body)
                            .await?;
                        return self
                            .finalize_response(response, cache_context.as_ref(), &method)
                            .await;
                    } else {
                        let response = self.serve_static_parts(req_parts, &index_path).await?;
                        return self
                            .finalize_response(response, cache_context.as_ref(), &method)
                            .await;
                    }
                }
            }
            // No index file found - return 403 (no directory listing)
            let response = self.forbidden("Directory listing denied")?;
            return self
                .finalize_response(response, cache_context.as_ref(), &method)
                .await;
        }

        // Step 3: Check for PHP file with PATH_INFO
        // This handles URLs like /index.php/page/1 or /blog.php/post/hello
        let path_info = if hidden {
            None
        } else {
            self.resolve_php_path_info(doc_root, &path)
        };
        if let Some(php_info) = path_info {
            made_from(&php_info.script_filename, Vec::new());
            let response = self
                .execute_php(
                    req_parts,
                    doc_root,
                    &php_info.script_filename,
                    &php_info.script_name,
                    &php_info.path_info,
                    body,
                )
                .await?;
            return self
                .finalize_response(response, cache_context.as_ref(), &method)
                .await;
        }

        // Step 4: Try files pattern (like Nginx try_files $uri $uri/ /index.php$is_args$args)
        // This is essential for WordPress, Laravel, and other frameworks with clean URLs
        if self.php_pool.is_available() {
            // Try /index.php with the original URI as PATH_INFO
            let front_controller = doc_root.join("index.php");
            if front_controller.is_file() && is_within_doc_root(doc_root, &front_controller) {
                let requested = if hidden { None } else { Some(file_path) };
                made_from(&front_controller, requested.into_iter().collect());
                debug!(
                    "Using front controller pattern: index.php with PATH_INFO={}",
                    path
                );
                let response = self
                    .execute_php(
                        req_parts,
                        doc_root,
                        &front_controller,
                        "/index.php",
                        &path,
                        body,
                    )
                    .await?;
                return self
                    .finalize_response(response, cache_context.as_ref(), &method)
                    .await;
            }
        }

        // Step 5: Nothing found - return 404
        let response = self.not_found()?;
        self.finalize_response(response, cache_context.as_ref(), &method)
            .await
    }

    /// Read a request body, enforcing `[server] max_body_size`.
    ///
    /// A `Content-Length` over the cap is refused before any of the body is
    /// read; everything else is streamed through a limit, so a chunked upload
    /// that declares no length (or under-declares it) is bounded too.
    async fn read_body_limited(
        &self,
        headers: &HeaderMap,
        body: hyper::body::Incoming,
    ) -> std::result::Result<Bytes, BodyLimitError> {
        let limit = self.config.server.max_body_size_bytes();

        if let Some(declared) = declared_content_length(headers) {
            if declared > limit {
                return Err(BodyLimitError::TooLarge);
            }
        }

        // A 32-bit host cannot buffer more than usize::MAX anyway.
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);

        match Limited::new(body, limit).collect().await {
            Ok(collected) => Ok(collected.to_bytes()),
            Err(err) if err.downcast_ref::<LengthLimitError>().is_some() => {
                Err(BodyLimitError::TooLarge)
            }
            Err(err) => Err(BodyLimitError::Read(anyhow!(
                "failed to read request body: {}",
                err
            ))),
        }
    }

    /// Check if a file is a PHP file
    fn is_php_file(&self, path: &Path) -> bool {
        crate::php::is_php_script(path)
    }

    /// Resolve PHP path with PATH_INFO support
    ///
    /// For a URL like /blog/index.php/post/123:
    /// - script_filename: /var/www/blog/index.php
    /// - script_name: /blog/index.php
    /// - path_info: /post/123
    fn resolve_php_path_info(&self, doc_root: &Path, uri_path: &str) -> Option<PhpPathInfo> {
        // Split the path and look for a PHP file
        let parts: Vec<&str> = uri_path.split('/').collect();
        let mut accumulated_path = String::new();

        for (i, part) in parts.iter().enumerate() {
            if !part.is_empty() {
                accumulated_path.push('/');
                accumulated_path.push_str(part);
            }

            // Check if this accumulated path is a PHP file
            if part.ends_with(".php") || part.contains(".php") {
                // Bail out of PATH_INFO resolution entirely rather than trying
                // a longer prefix of the same untrusted path.
                let script_path = self.resolve_path(doc_root, &accumulated_path)?;
                if script_path.is_file() && self.is_php_file(&script_path) {
                    // Found a PHP file - rest is PATH_INFO
                    let path_info = if i + 1 < parts.len() {
                        format!("/{}", parts[i + 1..].join("/"))
                    } else {
                        String::new()
                    };

                    return Some(PhpPathInfo {
                        script_filename: script_path,
                        script_name: accumulated_path,
                        path_info,
                    });
                }
            }
        }

        None
    }

    /// Execute a PHP script
    async fn execute_php(
        &self,
        req_parts: &hyper::http::request::Parts,
        doc_root: &Path,
        script_path: &Path,
        script_name: &str,
        path_info: &str,
        body: Vec<u8>,
    ) -> Result<Response<Full<Bytes>>> {
        // Check if PHP is available
        if !self.php_pool.is_available() {
            warn!("PHP requested but not available: {}", script_name);
            return self.internal_error("PHP is not available on this server");
        }

        debug!(
            "Executing PHP: script={}, script_name={}, path_info={}, body_len={}",
            script_path.display(),
            script_name,
            path_info,
            body.len()
        );

        // Choose execution mode: embed or CGI
        if self.php_pool.is_embed_mode() {
            match self
                .php_pool
                .execute_embed(
                    script_path,
                    req_parts,
                    doc_root,
                    script_name,
                    path_info,
                    &body,
                    &self.conn,
                )
                .await
            {
                Ok(resp) => self.build_embed_response(resp),
                Err(e) => {
                    warn!("PHP embed execution error: {}", e);
                    self.internal_error(&format!("PHP Error: {}", e))
                }
            }
        } else {
            // Execute PHP script with full CGI environment and POST body
            match self
                .php_pool
                .execute_cgi(
                    script_path,
                    req_parts,
                    doc_root,
                    script_name,
                    path_info,
                    &body,
                    &self.conn,
                )
                .await
            {
                Ok(output) => {
                    // Parse PHP output (may contain headers)
                    self.parse_php_response(output)
                }
                Err(e) => {
                    warn!("PHP execution error: {}", e);
                    self.internal_error(&format!("PHP Error: {}", e))
                }
            }
        }
    }

    /// Build HTTP response from embedded PHP output
    fn build_embed_response(&self, resp: PhpResponse) -> Result<Response<Full<Bytes>>> {
        let mut builder = Response::builder();

        let status = StatusCode::from_u16(resp.status_code).unwrap_or(StatusCode::OK);
        builder = builder.status(status);

        let mut content_type_set = false;
        // Headers is a Vec to support multiple headers with same name (e.g., Set-Cookie)
        for (name, value) in &resp.headers {
            if let Some((name, value)) = forwardable_php_header(name, value.as_bytes()) {
                content_type_set |= name == CONTENT_TYPE;
                builder = builder.header(name, value);
            }
        }

        if !content_type_set {
            builder = builder.header("Content-Type", "text/html; charset=utf-8");
        }

        builder = builder
            .header("Server", crate::SERVER_NAME)
            .header("X-Powered-By", format!("VeloServe/{}", crate::VERSION));

        Ok(builder
            .body(Full::new(Bytes::from(resp.body)))
            .unwrap_or_else(|_| {
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Full::new(Bytes::from("Internal Server Error")))
                    .unwrap()
            }))
    }

    /// Build the HTTP response from raw php-cgi output (headers + body).
    ///
    /// The body is passed on byte for byte: it may be an image or an archive.
    fn parse_php_response(&self, output: Vec<u8>) -> Result<Response<Full<Bytes>>> {
        let output = Bytes::from(output);
        let mut builder = Response::builder();
        let mut status = StatusCode::OK;
        let mut content_type = HeaderValue::from_static("text/html; charset=utf-8");
        let mut body = output.clone();

        if let Some((head_len, body_start)) = split_php_output(&output) {
            body = output.slice(body_start..);

            for line in output[..head_len].split(|byte| *byte == b'\n') {
                let Some(colon) = line.iter().position(|byte| *byte == b':') else {
                    continue;
                };
                let name = String::from_utf8_lossy(&line[..colon]);
                let name = name.trim();
                let value = line[colon + 1..].trim_ascii();

                if name.eq_ignore_ascii_case("status") {
                    if let Some(code) = value.split(|byte| *byte == b' ').next() {
                        status = StatusCode::from_bytes(code).unwrap_or(status);
                    }
                    continue;
                }

                let Some((name, value)) = forwardable_php_header(name, value) else {
                    continue;
                };
                if name == CONTENT_TYPE {
                    content_type = value;
                    continue;
                }
                if name == LOCATION && status == StatusCode::OK {
                    status = StatusCode::FOUND;
                }
                builder = builder.header(name, value);
            }
        }

        builder
            .status(status)
            .header(CONTENT_TYPE, content_type)
            .header("Server", crate::SERVER_NAME)
            .header("X-Powered-By", format!("VeloServe/{}", crate::VERSION))
            .body(Full::new(body))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    /// Serve a static file
    async fn serve_static_parts(
        &self,
        req_parts: &hyper::http::request::Parts,
        path: &Path,
    ) -> Result<Response<Full<Bytes>>> {
        // Only GET and HEAD for static files
        if req_parts.method != Method::GET && req_parts.method != Method::HEAD {
            return self.method_not_allowed();
        }

        self.static_handler.serve(path).await
    }

    /// Handle API requests
    ///
    /// Every route here is privileged — purging caches, queueing crawls,
    /// registering sites, and reading back the server configuration — and the
    /// control API shares the public listener with customer sites, so the
    /// credential is checked before any route is dispatched.
    async fn handle_api(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        let path = req.uri().path().to_string();
        let method = req.method().clone();

        if let Err(rejection) = self.authorize_api_request(req.headers()) {
            return self.api_auth_response(&method, &path, rejection);
        }

        if method == Method::GET && path == "/api/v1/status" {
            return self.api_status();
        }
        if method == Method::GET && path == "/api/v1/cache/stats" {
            return self.api_cache_stats();
        }
        if method == Method::GET && path == "/api/v1/cache/config" {
            return self.api_cache_config();
        }
        if (method == Method::GET || method == Method::POST) && path == "/api/v1/cache/purge" {
            return self.api_cache_purge(&req).await;
        }
        if method == Method::POST && path == "/api/v1/cache/invalidate" {
            return self.api_cache_invalidate(req).await;
        }
        if (method == Method::GET || method == Method::POST) && path == "/api/v1/cache/warm" {
            return self.api_cache_warm(req).await;
        }
        if method == Method::POST && path == "/api/v1/wordpress/register" {
            return self.api_wordpress_register(req).await;
        }
        if method == Method::GET && path == "/api/v1/metrics" {
            return self.api_metrics();
        }
        if method == Method::GET && path == "/api/v1/workers" {
            return self.api_workers();
        }

        self.not_found()
    }

    /// API: Server status
    fn api_status(&self) -> Result<Response<Full<Bytes>>> {
        let status = serde_json::json!({
            "status": "running",
            "version": crate::VERSION,
            "server": crate::SERVER_NAME,
            "php_available": self.php_pool.is_available(),
            "cache_enabled": self.config.cache.enable,
        });

        self.json_response(status)
    }

    /// API: Cache statistics
    fn api_cache_stats(&self) -> Result<Response<Full<Bytes>>> {
        self.json_response(serde_json::json!({
            "cache": self.cache.stats(),
            "warming": self.warmer.stats_json()
        }))
    }

    /// API: Cache configuration
    fn api_cache_config(&self) -> Result<Response<Full<Bytes>>> {
        let vhosts: Vec<serde_json::Value> = self
            .config
            .virtualhost
            .iter()
            .map(|vhost| {
                let (enabled, ttl, exclude) = if let Some(cache) = &vhost.cache {
                    (cache.enable, cache.ttl, cache.exclude.clone())
                } else {
                    (
                        self.config.cache.enable,
                        self.config.cache.default_ttl,
                        Vec::<String>::new(),
                    )
                };

                serde_json::json!({
                    "domain": vhost.domain,
                    "cache_enabled": enabled,
                    "ttl": ttl,
                    "exclude": exclude,
                })
            })
            .collect();

        self.json_response(serde_json::json!({
            "cache": {
                "enabled": self.config.cache.enable,
                "l1_enabled": self.config.cache.l1_enabled,
                "l2_enabled": self.config.cache.l2_enabled,
                "storage": self.config.cache.storage,
                "memory_limit": self.config.cache.memory_limit,
                "default_ttl": self.config.cache.default_ttl,
                "disk_path": self.config.cache.disk_path,
                "redis_url": self.config.cache.redis_url,
            },
            "vhosts": vhosts
        }))
    }

    /// API: Purge cache
    async fn api_cache_purge(
        &self,
        req: &Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        let target = match PurgeTarget::from_query(req.uri().query().unwrap_or("")) {
            Ok(target) => target,
            Err(message) => {
                return self.json_error_response(StatusCode::BAD_REQUEST, &message, None)
            }
        };

        let message = match target {
            PurgeTarget::Key(key) => {
                self.cache.remove(&key).await;
                format!("Purged cache key: {}", key)
            }
            PurgeTarget::Page { domain, path } => {
                let base_key = build_page_cache_key(&domain, &path);
                let key_prefix = format!("{}:", base_key);
                let mut purged = self.cache.purge_by_prefix_count(&key_prefix).await;
                purged += self.cache.remove_with_count(&base_key).await;
                format!("Purged page cache entries: {} ({})", key_prefix, purged)
            }
            PurgeTarget::Domain(domain) => {
                self.cache.purge_by_tag(&format!("domain:{}", domain)).await;
                format!("Purged cache for domain: {}", domain)
            }
            PurgeTarget::Tag(tag) => {
                self.cache.purge_by_tag(&tag).await;
                format!("Purged cache tag: {}", tag)
            }
            PurgeTarget::All => {
                self.cache.purge_all().await;
                "Purged all cache entries".to_string()
            }
        };

        self.json_response(serde_json::json!({
            "success": true,
            "message": message
        }))
    }

    /// API: Magento-compatible cache invalidation contract
    async fn api_cache_invalidate(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        let start = Instant::now();
        let headers = req.headers().clone();
        let request_id = self
            .request_id(&headers)
            .unwrap_or_else(generate_request_id);
        if let Err(err) = self.validate_invalidation_headers(&headers) {
            return self.json_error_response(
                StatusCode::BAD_REQUEST,
                &err.to_string(),
                Some(request_id),
            );
        }

        let body = match self.read_body_limited(&headers, req.into_body()).await {
            Ok(body) => body,
            Err(BodyLimitError::TooLarge) => {
                return self.json_error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body exceeds server.max_body_size",
                    Some(request_id),
                )
            }
            Err(BodyLimitError::Read(err)) => return Err(err),
        };
        let mut invalidation: InvalidationRequest = match serde_json::from_slice(&body) {
            Ok(payload) => payload,
            Err(err) => {
                return self.json_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "invalid invalidation payload: {}. expected JSON contract with scope/domain/paths/tags/groups",
                        err
                    ),
                    Some(request_id),
                )
            }
        };
        if let Err(err) = self.normalize_and_validate_invalidation(&mut invalidation) {
            return self.json_error_response(
                StatusCode::BAD_REQUEST,
                &err.to_string(),
                Some(request_id),
            );
        }

        let dedupe_key = self.dedupe_key(&invalidation, &headers);
        let guard_result = INVALIDATION_GUARD.evaluate(&dedupe_key);
        match guard_result {
            InvalidationGuardResult::RateLimited => {
                info!(
                    request_id = %request_id,
                    scope = %invalidation.scope.as_str(),
                    outcome = "rate_limited",
                    "cache invalidation rejected by rate guard"
                );
                return self.json_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "invalidation rate limit exceeded",
                    Some(request_id),
                );
            }
            InvalidationGuardResult::Accepted { deduped: true } => {
                info!(
                    request_id = %request_id,
                    scope = %invalidation.scope.as_str(),
                    outcome = "deduped",
                    latency_ms = start.elapsed().as_millis() as u64,
                    affected_keys = 0u64,
                    "cache invalidation request deduped"
                );
                return self.json_response_with_status(
                    StatusCode::ACCEPTED,
                    serde_json::json!({
                        "success": true,
                        "request_id": request_id,
                        "scope": invalidation.scope.as_str(),
                        "deduped": true,
                        "affected_keys": 0,
                        "outcome": "deduped"
                    }),
                );
            }
            InvalidationGuardResult::Accepted { deduped: false } => {}
        }

        let mut affected = 0usize;
        let scope = invalidation.scope.as_str().to_string();
        match invalidation.scope {
            InvalidationScope::Url => {
                let domain = invalidation
                    .domain
                    .as_deref()
                    .ok_or_else(|| anyhow!("domain is required for url scope"))?;
                for path in invalidation.paths {
                    if path.ends_with('*') {
                        let prefix = path.trim_end_matches('*').trim_end_matches('/');
                        let prefix_path = if prefix.is_empty() { "/" } else { prefix };
                        let prefix_key = build_page_cache_key(domain, prefix_path);
                        affected += self.cache.purge_by_prefix_count(&prefix_key).await;
                    } else {
                        let base_key = build_page_cache_key(domain, &path);
                        let key_prefix = format!("{}:", base_key);
                        affected += self.cache.purge_by_prefix_count(&key_prefix).await;
                        affected += self.cache.remove_with_count(&base_key).await;
                    }
                }
            }
            InvalidationScope::Tag => {
                for tag in invalidation.tags {
                    affected += self.cache.purge_by_tag_count(&tag).await;
                }
            }
            InvalidationScope::TagGroup => {
                let mut unique_tags = HashSet::new();
                for group in invalidation.groups {
                    for tag in group.tags {
                        unique_tags.insert(tag);
                    }
                }
                for tag in unique_tags {
                    affected += self.cache.purge_by_tag_count(&tag).await;
                }
            }
        }

        info!(
            request_id = %request_id,
            scope = %scope,
            outcome = "ok",
            latency_ms = start.elapsed().as_millis() as u64,
            affected_keys = affected as u64,
            "cache invalidation request processed"
        );

        self.json_response_with_status(
            StatusCode::OK,
            serde_json::json!({
                "success": true,
                "request_id": request_id,
                "scope": scope,
                "deduped": false,
                "affected_keys": affected,
                "outcome": "ok"
            }),
        )
    }

    /// API: Warm cache endpoints (queue-backed)
    async fn api_cache_warm(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        let (parts, incoming_body) = req.into_parts();
        let payload = if parts.method == Method::GET {
            let query = parts.uri.query().unwrap_or("");
            let urls: Vec<String> = query
                .split('&')
                .filter_map(|part| part.strip_prefix("url="))
                .map(|value| {
                    percent_encoding::percent_decode_str(value)
                        .decode_utf8_lossy()
                        .to_string()
                })
                .collect();
            let domain = self.query_param(query, "domain");
            let strategy = self.query_param(query, "strategy");
            WarmRequestPayload {
                urls,
                domain,
                trigger: Some("manual".to_string()),
                strategy,
            }
        } else {
            let body = match self.read_body_limited(&parts.headers, incoming_body).await {
                Ok(body) => body,
                Err(BodyLimitError::TooLarge) => {
                    return self.json_error_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "request body exceeds server.max_body_size",
                        None,
                    )
                }
                Err(BodyLimitError::Read(err)) => return Err(err),
            };
            serde_json::from_slice::<WarmRequestPayload>(&body).map_err(|err| {
                anyhow!(
                    "invalid warm request payload: {}. expected JSON with urls/domain/trigger/strategy",
                    err
                )
            })?
        };

        let outcome = self.warmer.enqueue_from_payload(payload).await?;
        self.json_response(serde_json::json!({
            "success": true,
            "outcome": outcome,
            "warming": self.warmer.stats_json()
        }))
    }

    /// API: WordPress plugin site registration
    async fn api_wordpress_register(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Result<Response<Full<Bytes>>> {
        let (parts, incoming_body) = req.into_parts();
        let body = match self.read_body_limited(&parts.headers, incoming_body).await {
            Ok(body) => body,
            Err(BodyLimitError::TooLarge) => {
                return self.json_error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body exceeds server.max_body_size",
                    None,
                )
            }
            Err(BodyLimitError::Read(err)) => return Err(err),
        };
        let payload: serde_json::Value =
            serde_json::from_slice(&body).unwrap_or(serde_json::json!({}));
        let node_id = payload
            .get("site_url")
            .and_then(|v| v.as_str())
            .map(|s| {
                let mut hasher = DefaultHasher::new();
                s.hash(&mut hasher);
                format!("wp-{:016x}", hasher.finish())
            })
            .unwrap_or_else(|| "local".to_string());
        let registered_at = jiff::Timestamp::now()
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        self.json_response(serde_json::json!({
            "node_id": node_id,
            "registered_at": registered_at
        }))
    }

    /// API: Metrics
    fn api_metrics(&self) -> Result<Response<Full<Bytes>>> {
        let cache_stats = self.cache.stats();
        let l1_hits = cache_stats["l1"]["hits"].as_u64().unwrap_or(0);
        let l2_hits = cache_stats["l2"]["hits"].as_u64().unwrap_or(0);
        let l1_misses = cache_stats["l1"]["misses"].as_u64().unwrap_or(0);
        let l2_misses = cache_stats["l2"]["misses"].as_u64().unwrap_or(0);
        let metrics = serde_json::json!({
            "requests_total": SERVER_METRICS.requests_total(),
            "cache_hits": l1_hits + l2_hits,
            "cache_misses": l1_misses + l2_misses,
            "cache_hit_rate": cache_stats["hit_rate"],
            "php_available": self.php_pool.is_available(),
            "cache_warming": self.warmer.stats_json(),
        });

        self.json_response(metrics)
    }

    /// API: Worker status
    fn api_workers(&self) -> Result<Response<Full<Bytes>>> {
        let workers = serde_json::json!({
            "http_workers": self.config.worker_threads(),
            "php_workers": if self.php_pool.is_available() {
                self.config.php.workers
            } else {
                0
            },
            "php_stats": self.php_pool.stats(),
        });

        self.json_response(workers)
    }

    /// Find virtual host for request
    fn find_vhost(
        &self,
        req: &Request<hyper::body::Incoming>,
    ) -> (PathBuf, Option<&crate::config::VirtualHostConfig>) {
        let host = req
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("localhost");

        let host = host.split(':').next().unwrap_or(host);

        match self.config.find_vhost(host) {
            Some(vhost) => (PathBuf::from(&vhost.root), Some(vhost)),
            None => (PathBuf::from("/var/www/html"), None),
        }
    }

    /// Resolve a request path to a file system path inside `doc_root`.
    ///
    /// Returns `None` when the request cannot be mapped into the document root,
    /// in which case the caller must not serve or execute anything.
    fn resolve_path(&self, doc_root: &Path, path: &str) -> Option<PathBuf> {
        let resolved = doc_root.join(normalize_request_path(path));

        if is_within_doc_root(doc_root, &resolved) {
            Some(resolved)
        } else {
            warn!(
                "Refusing request escaping document root: uri={}, doc_root={:?}",
                path, doc_root
            );
            None
        }
    }

    /// Generate cache key for request
    fn cache_key(
        &self,
        req: &Request<hyper::body::Incoming>,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> String {
        let host = req
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("localhost");
        let path = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or(req.uri().path());

        let scoped = build_page_cache_key_scoped(
            host,
            self.cache_site(req).as_deref(),
            self.cache_store(req).as_deref(),
            self.cache_variant(req).as_deref(),
            path,
            self.conn.is_https,
        );

        build_page_cache_key_with_vary(scoped, &self.cache_vary_values(req, vhost))
    }

    /// Read the vhost's configured `[virtualhost.cache] vary` headers off the request.
    ///
    /// A configured header that the request did not send is reported as `None`
    /// rather than dropped, so its absence stays part of the cache key. A header
    /// that is present but not valid UTF-8 is read lossily rather than treated as
    /// absent, so a malformed value cannot share the entry of a request that
    /// omitted the header entirely.
    fn cache_vary_values(
        &self,
        req: &Request<hyper::body::Incoming>,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> Vec<(String, Option<String>)> {
        let Some(vary) = vhost.and_then(|v| v.cache.as_ref()).map(|c| &c.vary) else {
            return Vec::new();
        };

        vary.iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(|name| {
                // `HeaderMap` lookup is already case-insensitive, so the configured
                // spelling needs no normalization here.
                let value = req
                    .headers()
                    .get(name)
                    .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
                (name.to_string(), value)
            })
            .collect()
    }

    fn cache_site(&self, req: &Request<hyper::body::Incoming>) -> Option<String> {
        req.headers()
            .get("x-veloserve-site")
            .or_else(|| req.headers().get("x-site-id"))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
    }

    fn cache_store(&self, req: &Request<hyper::body::Incoming>) -> Option<String> {
        req.headers()
            .get("x-magento-store")
            .or_else(|| req.headers().get("x-store-id"))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
    }

    fn cache_variant(&self, req: &Request<hyper::body::Incoming>) -> Option<String> {
        req.headers()
            .get("x-veloserve-cache-variant")
            .or_else(|| req.headers().get("accept-language"))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
    }

    fn query_param(&self, query: &str, key: &str) -> Option<String> {
        query.split('&').find_map(|part| {
            let (name, value) = part.split_once('=')?;
            if name == key {
                Some(
                    percent_encoding::percent_decode_str(value)
                        .decode_utf8_lossy()
                        .to_string(),
                )
            } else {
                None
            }
        })
    }

    fn request_id(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .get("x-veloserve-request-id")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string())
    }

    fn validate_invalidation_headers(&self, headers: &HeaderMap) -> Result<()> {
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !content_type
            .to_ascii_lowercase()
            .starts_with("application/json")
        {
            return Err(anyhow!(
                "invalid content-type for invalidation request (expected application/json)"
            ));
        }

        let allowed_custom_headers = [
            "x-veloserve-request-id",
            "x-idempotency-key",
            "x-magento-host",
            "x-magento-tags-pattern",
        ];

        for (name, _) in headers {
            let header_name = name.as_str().to_ascii_lowercase();
            if header_name.starts_with("x-")
                && !allowed_custom_headers.contains(&header_name.as_str())
            {
                return Err(anyhow!(
                    "unsupported custom header in invalidation request: {}",
                    header_name
                ));
            }
        }

        Ok(())
    }

    fn normalize_and_validate_invalidation(&self, req: &mut InvalidationRequest) -> Result<()> {
        if req.paths.len() > INVALIDATION_MAX_TARGETS || req.tags.len() > INVALIDATION_MAX_TARGETS {
            return Err(anyhow!(
                "invalidation fan-out exceeds {} targets",
                INVALIDATION_MAX_TARGETS
            ));
        }
        if req.groups.len() > INVALIDATION_MAX_GROUPS {
            return Err(anyhow!(
                "invalidation group count exceeds {}",
                INVALIDATION_MAX_GROUPS
            ));
        }

        if let Some(domain) = &req.domain {
            req.domain = Some(normalize_domain(domain)?);
        }
        req.paths = req
            .paths
            .iter()
            .map(|path| normalize_invalidation_path(path))
            .collect::<Result<Vec<_>>>()?;
        req.tags = req
            .tags
            .iter()
            .map(|tag| normalize_tag(tag))
            .collect::<Result<Vec<_>>>()?;
        for group in &mut req.groups {
            group.name = normalize_tag(&group.name)?;
            if group.tags.len() > INVALIDATION_MAX_TAGS_PER_GROUP {
                return Err(anyhow!(
                    "group {} exceeds {} tags",
                    group.name,
                    INVALIDATION_MAX_TAGS_PER_GROUP
                ));
            }
            group.tags = group
                .tags
                .iter()
                .map(|tag| normalize_tag(tag))
                .collect::<Result<Vec<_>>>()?;
        }

        match req.scope {
            InvalidationScope::Url => {
                if req.domain.is_none() {
                    return Err(anyhow!("domain is required for url scope"));
                }
                if req.paths.is_empty() {
                    return Err(anyhow!(
                        "paths must contain at least one entry for url scope"
                    ));
                }
                if !req.tags.is_empty() || !req.groups.is_empty() {
                    return Err(anyhow!(
                        "url scope only allows domain + paths fields in payload"
                    ));
                }
            }
            InvalidationScope::Tag => {
                if req.tags.is_empty() {
                    return Err(anyhow!(
                        "tags must contain at least one entry for tag scope"
                    ));
                }
                if req.domain.is_some() || !req.paths.is_empty() || !req.groups.is_empty() {
                    return Err(anyhow!("tag scope only allows tags field in payload"));
                }
            }
            InvalidationScope::TagGroup => {
                if req.groups.is_empty() {
                    return Err(anyhow!(
                        "groups must contain at least one entry for tag_group scope"
                    ));
                }
                if req.domain.is_some() || !req.paths.is_empty() || !req.tags.is_empty() {
                    return Err(anyhow!(
                        "tag_group scope only allows groups field in payload"
                    ));
                }
                let total_tags = req
                    .groups
                    .iter()
                    .map(|group| group.tags.len())
                    .sum::<usize>();
                if total_tags > INVALIDATION_MAX_TARGETS {
                    return Err(anyhow!(
                        "tag_group fan-out exceeds {} tags",
                        INVALIDATION_MAX_TARGETS
                    ));
                }
            }
        }

        Ok(())
    }

    fn dedupe_key(&self, req: &InvalidationRequest, headers: &HeaderMap) -> String {
        let header_key = headers
            .get("x-idempotency-key")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string());

        if let Some(key) = req
            .idempotency_key
            .as_ref()
            .and_then(|value| {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            })
            .or(header_key)
        {
            return format!("idempotency:{}", key);
        }

        let mut hasher = DefaultHasher::new();
        req.scope.as_str().hash(&mut hasher);
        req.domain.hash(&mut hasher);
        req.paths.hash(&mut hasher);
        req.tags.hash(&mut hasher);
        for group in &req.groups {
            group.name.hash(&mut hasher);
            group.tags.hash(&mut hasher);
        }
        format!("fingerprint:{:x}", hasher.finish())
    }

    fn cache_context(
        &self,
        req: &Request<hyper::body::Incoming>,
        path: &str,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> Option<CacheContext> {
        if !self.config.cache.enable || !self.is_cacheable_request(req, path, vhost) {
            return None;
        }

        let host = req
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("localhost");
        let host = host.split(':').next().unwrap_or(host).to_string();

        let ttl = vhost
            .and_then(|v| v.cache.as_ref().map(|c| c.ttl))
            .unwrap_or(self.config.cache.default_ttl);

        Some(CacheContext {
            key: self.cache_key(req, vhost),
            domain: host,
            path: path.to_string(),
            ttl: Duration::from_secs(ttl),
            vary: vhost
                .and_then(|v| v.cache.as_ref())
                .map(|c| {
                    c.vary
                        .iter()
                        .map(|name| name.trim().to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default(),
            origin: PageOrigin::starting_now(),
        })
    }

    fn is_cacheable_request(
        &self,
        req: &Request<hyper::body::Incoming>,
        path: &str,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> bool {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return false;
        }
        if req.uri().query().is_some() {
            return false;
        }
        if self.is_authenticated_request(req) {
            return false;
        }

        if let Some(vhost) = vhost {
            if let Some(vhost_cache) = &vhost.cache {
                if !vhost_cache.enable {
                    return false;
                }
                if self.is_excluded_path(path, &vhost_cache.exclude) {
                    return false;
                }
            }
        }

        true
    }

    fn is_authenticated_request(&self, req: &Request<hyper::body::Incoming>) -> bool {
        if req.headers().contains_key("authorization") {
            return true;
        }

        let Some(cookie_header) = req.headers().get("cookie").and_then(|h| h.to_str().ok()) else {
            return false;
        };
        let cookie = cookie_header.to_ascii_lowercase();
        cookie.contains("wordpress_logged_in")
            || cookie.contains("phpsessid")
            || cookie.contains("session")
            || cookie.contains("auth")
            || cookie.contains("token")
            || cookie.contains("woocommerce")
    }

    fn is_excluded_path(&self, path: &str, rules: &[String]) -> bool {
        rules.iter().any(|rule| {
            if let Some(prefix) = rule.strip_suffix('*') {
                path.starts_with(prefix)
            } else {
                path == rule || path.starts_with(&format!("{}/", rule.trim_end_matches('/')))
            }
        })
    }

    fn cached_response(
        &self,
        method: &Method,
        cached: &CachedResponse,
    ) -> Result<Response<Full<Bytes>>> {
        let body = cached.data.as_slice();
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, cached.content_type.as_str())
            .header("Server", crate::SERVER_NAME)
            .header("X-Powered-By", format!("VeloServe/{}", crate::VERSION))
            .header("X-Cache", "HIT");

        // Replay the headers the application set on the miss, so the same URL
        // is not security-hardened from origin and bare from cache.
        for (name, value) in &cached.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }

        if method == Method::HEAD {
            builder = builder.header(CONTENT_LENGTH, body.len().to_string());
            return builder
                .body(Full::new(Bytes::new()))
                .map_err(|e| anyhow!("Failed to build cached HEAD response: {}", e));
        }

        builder
            .body(Full::new(Bytes::from(body.to_vec())))
            .map_err(|e| anyhow!("Failed to build cached response: {}", e))
    }

    async fn finalize_response(
        &self,
        response: Response<Full<Bytes>>,
        cache_context: Option<&CacheContext>,
        method: &Method,
    ) -> Result<Response<Full<Bytes>>> {
        let Some(context) = cache_context else {
            return Ok(response);
        };

        if method != Method::GET {
            return Ok(response);
        }

        if response.status() != StatusCode::OK {
            return Ok(response);
        }

        if response.headers().contains_key(SET_COOKIE) {
            return Ok(response);
        }

        let cache_control = response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if cache_control.contains("no-store") || cache_control.contains("private") {
            return Ok(response);
        }

        if !variant_is_in_cache_key(response.headers(), &context.vary) {
            return Ok(response);
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("text/html; charset=utf-8")
            .to_string();
        if !content_type.to_ascii_lowercase().starts_with("text/html") {
            return Ok(response);
        }

        let headers = Self::cacheable_response_headers(response.headers());

        let (parts, body) = response.into_parts();
        let body = body.collect().await?.to_bytes();
        let body_vec = body.to_vec();

        self.cache
            .set_with_ttl(
                &context.key,
                body_vec,
                &content_type,
                headers,
                vec![
                    format!("domain:{}", context.domain),
                    format!("path:{}{}", context.domain, context.path),
                ],
                context.ttl,
                context.origin.clone(),
            )
            .await;

        let mut response = Response::from_parts(parts, Full::new(body));
        response
            .headers_mut()
            .insert("X-Cache", HeaderValue::from_static("MISS"));
        Ok(response)
    }

    /// Pick the response headers worth storing next to a cached body.
    ///
    /// Everything in `UNCACHEABLE_RESPONSE_HEADERS` is dropped; the rest is
    /// replayed verbatim by `cached_response`.
    fn cacheable_response_headers(headers: &HeaderMap) -> Vec<(String, String)> {
        headers
            .iter()
            .filter(|(name, _)| !UNCACHEABLE_RESPONSE_HEADERS.contains(&name.as_str()))
            .filter_map(|(name, value)| {
                // A value we cannot render back as text can never be replayed.
                let value = value.to_str().ok()?;
                Some((name.as_str().to_string(), value.to_string()))
            })
            .collect()
    }

    // === Response Helpers ===

    /// Replace a server-generated error body with the virtual host's
    /// `error_pages` entry for that status code.
    ///
    /// Only responses VeloServe built itself are eligible: a 404 or a 500 that
    /// came out of a PHP application keeps the application's own body, the way
    /// nginx leaves upstream errors alone unless told to intercept them.
    ///
    /// Any failure to read the configured page is logged and falls back to the
    /// built-in body, so a mistyped path cannot turn an error into a worse one.
    async fn apply_error_page(
        &self,
        mut response: Response<Full<Bytes>>,
        doc_root: &Path,
        vhost: Option<&crate::config::VirtualHostConfig>,
    ) -> Response<Full<Bytes>> {
        if response
            .headers_mut()
            .remove(INTERNAL_ERROR_MARKER)
            .is_none()
        {
            return response;
        }

        let status = response.status();
        let Some(configured) = vhost.and_then(|v| v.error_pages.get(&status.as_u16())) else {
            return response;
        };

        // Resolved like a request path: `..` cannot escape the document root,
        // and a page that is a symlink out of it is refused (falls back to the
        // built-in body) rather than read.
        let Some(page_path) = self.resolve_path(doc_root, configured) else {
            warn!(
                "Ignoring custom error page for {}: {} resolves outside the document root",
                status.as_u16(),
                configured
            );
            return response;
        };

        // Serving a PHP error page as a static file would hand out its source,
        // and executing it here would re-enter the request pipeline.
        if self.is_php_file(&page_path) {
            warn!(
                "Ignoring custom error page for {}: PHP error pages are not supported ({})",
                status.as_u16(),
                configured
            );
            return response;
        }

        let body = match read_error_page(&page_path).await {
            Ok(body) => body,
            Err(e) => {
                warn!(
                    "Custom error page for {} is unusable ({}): {}",
                    status.as_u16(),
                    page_path.display(),
                    e
                );
                return response;
            }
        };

        debug!(
            "Serving custom error page {} for status {}",
            page_path.display(),
            status.as_u16()
        );

        let content_type = self.static_handler.guess_mime_type(&page_path);
        let (mut parts, _) = response.into_parts();
        parts
            .headers
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        // hyper derives the length from the new body.
        parts.headers.remove(CONTENT_LENGTH);

        Response::from_parts(parts, Full::new(Bytes::from(body)))
    }

    fn health_check(&self) -> Result<Response<Full<Bytes>>> {
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "text/plain")
            .header("Server", crate::SERVER_NAME)
            .body(Full::new(Bytes::from("OK")))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn not_found(&self) -> Result<Response<Full<Bytes>>> {
        let body = r#"<!DOCTYPE html>
<html>
<head><title>404 Not Found</title></head>
<body>
<h1>404 Not Found</h1>
<p>The requested resource was not found on this server.</p>
<hr>
<p><em>VeloServe</em></p>
</body>
</html>"#;

        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Server", crate::SERVER_NAME)
            .header(INTERNAL_ERROR_MARKER, "1")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn forbidden(&self, message: &str) -> Result<Response<Full<Bytes>>> {
        let body = format!(
            r#"<!DOCTYPE html>
<html>
<head><title>403 Forbidden</title></head>
<body>
<h1>403 Forbidden</h1>
<p>{}</p>
<hr>
<p><em>VeloServe</em></p>
</body>
</html>"#,
            message
        );

        Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Server", crate::SERVER_NAME)
            .header(INTERNAL_ERROR_MARKER, "1")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn payload_too_large(&self) -> Result<Response<Full<Bytes>>> {
        let body = r#"<!DOCTYPE html>
<html>
<head><title>413 Payload Too Large</title></head>
<body>
<h1>413 Payload Too Large</h1>
<p>The request body exceeds the maximum size accepted by this server.</p>
<hr>
<p><em>VeloServe</em></p>
</body>
</html>"#;

        Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Server", crate::SERVER_NAME)
            .header("Connection", "close")
            .header(INTERNAL_ERROR_MARKER, "1")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn method_not_allowed(&self) -> Result<Response<Full<Bytes>>> {
        Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header("Content-Type", "text/plain")
            .header("Server", crate::SERVER_NAME)
            .header("Allow", "GET, HEAD, POST")
            .header(INTERNAL_ERROR_MARKER, "1")
            .body(Full::new(Bytes::from("Method Not Allowed")))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn internal_error(&self, message: &str) -> Result<Response<Full<Bytes>>> {
        let body = format!(
            r#"<!DOCTYPE html>
<html>
<head><title>500 Internal Server Error</title></head>
<body>
<h1>500 Internal Server Error</h1>
<p>{}</p>
<hr>
<p><em>VeloServe</em></p>
</body>
</html>"#,
            message
        );

        Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Server", crate::SERVER_NAME)
            .header(INTERNAL_ERROR_MARKER, "1")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    fn json_response(&self, data: serde_json::Value) -> Result<Response<Full<Bytes>>> {
        self.json_response_with_status(StatusCode::OK, data)
    }

    fn json_response_with_status(
        &self,
        status: StatusCode,
        data: serde_json::Value,
    ) -> Result<Response<Full<Bytes>>> {
        let body = serde_json::to_string_pretty(&data)?;

        Response::builder()
            .status(status)
            .header("Content-Type", "application/json")
            .header("Server", crate::SERVER_NAME)
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| anyhow!("Failed to build response: {}", e))
    }

    /// Check the control-API credential on an `/api/v1/*` request
    ///
    /// Fails closed: with no token configured there is no credential a caller
    /// could present, so every request is refused rather than served anonymously.
    fn authorize_api_request(&self, headers: &HeaderMap) -> Result<(), ApiAuthRejection> {
        let presented = bearer_token(headers);

        // Every configured token is compared, with no early exit, so the time
        // taken does not reveal which token matched or how many are configured.
        let mut configured = false;
        let mut matched = false;
        for expected in self.config.api.accepted_tokens() {
            configured = true;
            if let Some(presented) = presented {
                matched |= constant_time_eq(presented.as_bytes(), expected.as_bytes());
            }
        }

        if !configured {
            return Err(ApiAuthRejection::NotConfigured);
        }
        if matched {
            Ok(())
        } else {
            Err(ApiAuthRejection::Unauthorized)
        }
    }

    /// Build the refusal for an unauthorized control-API request
    fn api_auth_response(
        &self,
        method: &Method,
        path: &str,
        rejection: ApiAuthRejection,
    ) -> Result<Response<Full<Bytes>>> {
        match rejection {
            ApiAuthRejection::NotConfigured => {
                warn!(
                    "refused {} {}: control API has no tokens configured (set [api] tokens or {})",
                    method,
                    path,
                    crate::config::API_TOKEN_ENV_VAR
                );
                self.json_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "control API is disabled: no API tokens are configured on this server",
                    None,
                )
            }
            ApiAuthRejection::Unauthorized => {
                warn!("refused {} {}: missing or invalid API token", method, path);
                let mut response = self.json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "control API requires a valid `Authorization: Bearer <token>` header",
                    None,
                )?;
                response.headers_mut().insert(
                    WWW_AUTHENTICATE,
                    HeaderValue::from_static("Bearer realm=\"veloserve-api\""),
                );
                Ok(response)
            }
        }
    }

    fn json_error_response(
        &self,
        status: StatusCode,
        message: &str,
        request_id: Option<String>,
    ) -> Result<Response<Full<Bytes>>> {
        let mut payload = serde_json::json!({
            "success": false,
            "error": message,
        });
        if let Some(request_id) = request_id {
            payload["request_id"] = serde_json::Value::String(request_id);
        }
        self.json_response_with_status(status, payload)
    }
}

/// What `/api/v1/cache/purge` was asked to purge.
#[derive(Debug, PartialEq, Eq)]
enum PurgeTarget {
    All,
    Key(String),
    Tag(String),
    Domain(String),
    Page { domain: String, path: String },
}

impl PurgeTarget {
    /// Only an empty query means "everything". Anything not understood is an
    /// error: ignoring it would empty the cache of every site on the server.
    fn from_query(query: &str) -> std::result::Result<Self, String> {
        let (mut key, mut tag, mut domain, mut path) = (None, None, None, None);

        for part in query.split('&').filter(|part| !part.is_empty()) {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            let slot = match name {
                "key" => &mut key,
                "tag" => &mut tag,
                "domain" => &mut domain,
                "path" => &mut path,
                _ => {
                    return Err(format!(
                        "unknown parameter \"{}\": use key, tag, domain, or domain with path",
                        name
                    ))
                }
            };
            if value.is_empty() {
                return Err(format!("parameter \"{}\" has no value", name));
            }
            let value = percent_encoding::percent_decode_str(value)
                .decode_utf8_lossy()
                .into_owned();
            if slot.replace(value).is_some() {
                return Err(format!("parameter \"{}\" is given more than once", name));
            }
        }

        match (key, tag, domain, path) {
            (None, None, None, None) => Ok(Self::All),
            (Some(key), None, None, None) => Ok(Self::Key(key)),
            (None, Some(tag), None, None) => Ok(Self::Tag(tag)),
            (None, None, Some(domain), None) => Ok(Self::Domain(domain)),
            (None, None, Some(domain), Some(path)) => Ok(Self::Page { domain, path }),
            (None, None, None, Some(_)) => Err("path needs a domain as well".to_string()),
            _ => Err("use only one of key, tag and domain".to_string()),
        }
    }
}

/// Check a header set by a PHP script and convert it, or `None` when it must
/// not or cannot be sent to the client.
///
/// Converting here rather than in the response builder keeps one malformed
/// header from failing the whole response.
fn forwardable_php_header(name: &str, value: &[u8]) -> Option<(HeaderName, HeaderValue)> {
    let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
    if PHP_HEADERS_NOT_FORWARDED.contains(&name.as_str()) {
        return None;
    }
    Some((name, HeaderValue::from_bytes(value).ok()?))
}

/// Find the end of the header block in php-cgi output.
///
/// Returns the length of the block and where the body starts, or `None` when
/// the output is all body, as it is for the php command line binary.
fn split_php_output(output: &[u8]) -> Option<(usize, usize)> {
    /// A bare `\n\n` this far in is more likely to be a blank line in the page.
    const MAX_LF_HEADER_BYTES: usize = 500;

    if !output.first()?.is_ascii_alphabetic() {
        return None;
    }

    let first_line = output.split(|byte| *byte == b'\n').next()?;
    let colon = first_line.iter().position(|byte| *byte == b':')?;
    let valid_name = first_line[..colon]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !valid_name || first_line.contains(&b'{') {
        return None;
    }

    for (index, _) in output.iter().enumerate().filter(|(_, b)| **b == b'\n') {
        let rest = &output[index + 1..];
        if rest.starts_with(b"\r\n") {
            return Some((index, index + 3));
        }
        if rest.starts_with(b"\n") {
            return (index < MAX_LF_HEADER_BYTES).then_some((index, index + 2));
        }
    }
    None
}

/// Whether everything the response varies on is part of its cache key.
///
/// Otherwise one visitor's variant would be served to all of them.
/// `key_headers` are the virtual host's `[virtualhost.cache] vary` headers.
fn variant_is_in_cache_key(headers: &HeaderMap, key_headers: &[String]) -> bool {
    let in_key = |name: &str| key_headers.iter().any(|header| header == name);

    if headers.contains_key(CONTENT_ENCODING) && !in_key("accept-encoding") {
        return false;
    }

    headers.get_all(VARY).iter().all(|value| {
        String::from_utf8_lossy(value.as_bytes())
            .to_ascii_lowercase()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .all(|name| match name {
                "*" => false,
                // An unencoded body, checked above, suits every client.
                "accept-encoding" => true,
                // Requests with a login or session cookie never get here.
                "cookie" => true,
                name => in_key(name),
            })
    })
}

/// Percent-decode a request path and reduce it to a relative path that cannot
/// escape the document root it is joined onto.
///
/// Only `Component::Normal` segments survive. That drops `..` (traversal), `.`,
/// and — the part that matters most — a root component, because `Path::join`
/// with an absolute path throws the document root away entirely. Decoding
/// happens before normalization, so `%2f` and `%2e%2e` are treated exactly like
/// a literal `/` and `..`.
fn normalize_request_path(path: &str) -> PathBuf {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .to_string();

    PathBuf::from(&decoded)
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect()
}

/// Whether a normalized request path names a hidden file or a file in a hidden
/// directory: `.env`, `.git/config`, `.htaccess` and the like.
///
/// They hold passwords and source code, and end up in document roots all the
/// time. `/.well-known/` is the one hidden directory meant for the public
/// (RFC 8615); certificate authorities read it.
fn is_hidden_path(path: &Path) -> bool {
    path.components().enumerate().any(|(i, component)| {
        let name = component.as_os_str();
        name.as_encoded_bytes().starts_with(b".") && !(i == 0 && name == ".well-known")
    })
}

/// PHP files VeloServe does not run. Apache setups do run or hide them, so
/// sending them as a download would publish their source.
fn is_unsupported_php_source(path: &Path) -> bool {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    ["php3", "php4", "php5", "php7", "php8", "phps"]
        .iter()
        .any(|name| extension.eq_ignore_ascii_case(name))
}

/// Verify that a resolved path really lives inside `doc_root` on disk.
///
/// `normalize_request_path` already guarantees containment lexically;
/// canonicalizing covers the one case it cannot see, a symlink under the
/// document root pointing out of it — on shared hosting, at another tenant.
fn is_within_doc_root(doc_root: &Path, resolved: &Path) -> bool {
    let real_target = match std::fs::canonicalize(resolved) {
        Ok(target) => target,
        // Nothing on disk to serve or execute, so there is nothing to leak;
        // the lexical normalization above is all this path needs.
        Err(_) => return true,
    };

    match std::fs::canonicalize(doc_root) {
        Ok(real_root) => real_target.starts_with(&real_root),
        // The document root itself cannot be resolved - refuse rather than
        // guess at what the target is relative to.
        Err(_) => false,
    }
}

/// Why a control-API request was refused
enum ApiAuthRejection {
    /// No token is configured, so the control API is unusable by anyone
    NotConfigured,
    /// A token is configured, but the request did not present a matching one
    Unauthorized,
}

/// Extract the credential from an `Authorization: Bearer <token>` header
///
/// The WordPress plugin already sends this shape, so the server is meeting a
/// contract its clients implement rather than defining a new one.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Compare two secrets without leaking their common prefix through timing
///
/// Length is compared eagerly — that only reveals how long the token is, which
/// an attacker gains nothing from — but equal-length candidates are always
/// compared in full.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn normalize_domain(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(anyhow!("domain cannot be empty"));
    }
    let host = trimmed.split(':').next().unwrap_or(&trimmed).to_string();
    if !host
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '.')
    {
        return Err(anyhow!("domain contains invalid characters"));
    }
    Ok(host)
}

fn normalize_invalidation_path(raw: &str) -> Result<String> {
    let mut path = raw.trim().to_string();
    if path.is_empty() {
        return Err(anyhow!("path cannot be empty"));
    }
    if !path.starts_with('/') {
        path = format!("/{}", path);
    }
    let wildcard = path.ends_with('*');
    let without_wildcard = if wildcard {
        path.trim_end_matches('*').to_string()
    } else {
        path
    };
    let mut normalized = String::with_capacity(without_wildcard.len() + usize::from(wildcard));
    let mut last_was_slash = false;
    for ch in without_wildcard.chars() {
        if ch == '/' {
            if !last_was_slash {
                normalized.push('/');
            }
            last_was_slash = true;
        } else {
            normalized.push(ch);
            last_was_slash = false;
        }
    }

    if normalized.is_empty() {
        normalized.push('/');
    } else if normalized != "/" {
        normalized = normalized.trim_end_matches('/').to_string();
    }
    if wildcard {
        normalized.push('*');
    }
    Ok(normalized)
}

fn normalize_tag(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(anyhow!("tag cannot be empty"));
    }
    let mut normalized = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-' | '/' | '.') {
            normalized.push(ch);
        } else if ch.is_whitespace() {
            normalized.push('_');
        } else {
            return Err(anyhow!("tag contains unsupported characters"));
        }
    }
    Ok(normalized)
}

fn declared_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_request_id() -> String {
    format!("inv-{}", now_epoch_secs())
}

/// Read a custom error page, rejecting anything that is not a small regular file.
async fn read_error_page(path: &Path) -> Result<Vec<u8>> {
    let metadata = tokio::fs::metadata(path).await?;

    if !metadata.is_file() {
        return Err(anyhow!("not a regular file"));
    }

    if metadata.len() > MAX_ERROR_PAGE_BYTES {
        return Err(anyhow!(
            "{} bytes exceeds the {} byte limit",
            metadata.len(),
            MAX_ERROR_PAGE_BYTES
        ));
    }

    Ok(tokio::fs::read(path).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_authorization(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn bearer_token_reads_the_credential() {
        let headers = headers_with_authorization("Bearer s3cret");
        assert_eq!(bearer_token(&headers), Some("s3cret"));
    }

    #[test]
    fn bearer_scheme_is_case_insensitive() {
        // curl, WordPress and hand-written clients all disagree on casing.
        for value in ["bearer s3cret", "BEARER s3cret", "BeArEr s3cret"] {
            assert_eq!(
                bearer_token(&headers_with_authorization(value)),
                Some("s3cret")
            );
        }
    }

    #[test]
    fn bearer_token_rejects_other_schemes_and_empty_credentials() {
        for value in ["Basic s3cret", "s3cret", "Bearer", "Bearer    "] {
            assert_eq!(
                bearer_token(&headers_with_authorization(value)),
                None,
                "value: {:?}",
                value
            );
        }
    }

    #[test]
    fn missing_authorization_header_yields_no_token() {
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn constant_time_eq_matches_only_identical_secrets() {
        assert!(constant_time_eq(b"s3cret", b"s3cret"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"s3cret", b"s3crat"));
        // A correct prefix must not pass.
        assert!(!constant_time_eq(b"s3cret", b"s3cre"));
        assert!(!constant_time_eq(b"s3cre", b"s3cret"));
    }

    // --- PHP output (#77) ---
    #[test]
    fn php_output_is_split_at_the_first_blank_line() {
        let crlf = b"Content-Type: text/plain\r\nETag: x\r\n\r\nbody\n\nmore";
        let (head, body) = split_php_output(crlf).unwrap();
        assert_eq!(&crlf[..head], b"Content-Type: text/plain\r\nETag: x\r");
        assert_eq!(&crlf[body..], b"body\n\nmore");

        let lf = b"Status: 404\n\nbody\r\n\r\nmore";
        let (head, body) = split_php_output(lf).unwrap();
        assert_eq!(&lf[..head], b"Status: 404");
        assert_eq!(&lf[body..], b"body\r\n\r\nmore");
    }

    #[test]
    fn php_output_without_headers_is_all_body() {
        for output in [
            "",
            "<p>a: b</p>\n\n",
            "plain text\n\nmore",
            "body { color: red }\n\n",
            "Name: no blank line",
        ] {
            assert_eq!(split_php_output(output.as_bytes()), None, "{output:?}");
        }
    }

    #[test]
    fn php_cannot_set_framing_or_malformed_headers() {
        for name in [
            "Transfer-Encoding",
            "Content-Length",
            "CONNECTION",
            "Server",
        ] {
            assert!(forwardable_php_header(name, b"x").is_none(), "{name}");
        }
        assert!(forwardable_php_header(INTERNAL_ERROR_MARKER, b"1").is_none());
        assert!(forwardable_php_header("bad name", b"x").is_none());
        assert!(forwardable_php_header("X-Bad", b"a\0b").is_none());
        assert!(forwardable_php_header("X-Good", b"caf\xc3\xa9").is_some());
    }

    #[test]
    fn responses_are_cached_only_when_the_key_covers_their_variants() {
        let covered = |headers: &[(&'static str, &'static str)], key: &[&str]| {
            let headers = headers
                .iter()
                .map(|(name, value)| {
                    (
                        HeaderName::from_static(name),
                        HeaderValue::from_static(value),
                    )
                })
                .collect();
            let key: Vec<String> = key.iter().map(|name| name.to_string()).collect();
            variant_is_in_cache_key(&headers, &key)
        };

        assert!(covered(&[], &[]));
        assert!(covered(&[("vary", "Accept-Encoding, Cookie")], &[]));
        assert!(!covered(&[("vary", "*")], &["accept-encoding"]));
        assert!(!covered(&[("vary", "Accept-Language")], &[]));
        assert!(covered(
            &[("vary", "Accept-Language")],
            &["accept-language"]
        ));
        assert!(!covered(&[("vary", "Cookie"), ("vary", "Origin")], &[]));
        assert!(!covered(&[("content-encoding", "gzip")], &[]));
        assert!(covered(
            &[("content-encoding", "gzip")],
            &["accept-encoding"]
        ));
    }

    // --- document-root containment (#37) ---
    #[test]
    fn normalizes_ordinary_paths() {
        assert_eq!(
            normalize_request_path("/index.html"),
            PathBuf::from("index.html")
        );
        assert_eq!(
            normalize_request_path("/blog/post/index.php"),
            PathBuf::from("blog/post/index.php")
        );
        assert_eq!(
            normalize_request_path("/my%20file.txt"),
            PathBuf::from("my file.txt")
        );
        assert_eq!(normalize_request_path("/"), PathBuf::new());
    }

    #[test]
    fn hidden_paths_are_recognized_after_decoding() {
        let hidden = |path: &str| is_hidden_path(&normalize_request_path(path));

        for path in [
            "/.env",
            "/%2eenv",
            "/.git/config",
            "/shop/.git/HEAD",
            "/%2Fshop%2F.env",
            "/.well-known/.secret",
            "/shop/.well-known/x",
            "/...",
        ] {
            assert!(hidden(path), "{}", path);
        }
        for path in [
            "/",
            "/a.b/c.env",
            "/./index.html",
            "/shop/../index.html",
            "/.well-known/acme-challenge/token",
        ] {
            assert!(!hidden(path), "{}", path);
        }
    }

    #[test]
    fn strips_traversal_segments() {
        assert_eq!(
            normalize_request_path("/../../etc/passwd"),
            PathBuf::from("etc/passwd")
        );
        assert_eq!(
            normalize_request_path("/a/../../b/./c"),
            PathBuf::from("a/b/c")
        );
        assert_eq!(
            normalize_request_path("/%2e%2e/%2e%2e/etc/passwd"),
            PathBuf::from("etc/passwd")
        );
    }

    /// The regression this whole change exists for: an encoded separator used
    /// to survive the leading-slash trim, decode into a root component, and
    /// make `Path::join` discard the document root.
    #[test]
    fn encoded_separators_cannot_produce_an_absolute_path() {
        let doc_root = Path::new("/home/alice/public_html");

        for uri in [
            "/%2Fetc%2Fpasswd",
            "/%2fhome%2fbob%2fpublic_html%2fwp-config.php",
            "//etc/passwd",
        ] {
            let normalized = normalize_request_path(uri);
            assert!(
                normalized.is_relative(),
                "{} normalized to an absolute path: {:?}",
                uri,
                normalized
            );
            assert!(
                doc_root.join(&normalized).starts_with(doc_root),
                "{} escaped the document root",
                uri
            );
        }
    }

    #[test]
    fn containment_allows_files_under_the_doc_root() {
        let doc_root = tempfile::tempdir().expect("create doc root");
        let nested = doc_root.path().join("assets");
        std::fs::create_dir(&nested).expect("create nested dir");
        std::fs::write(nested.join("app.css"), "body{}").expect("write file");

        assert!(is_within_doc_root(doc_root.path(), doc_root.path()));
        assert!(is_within_doc_root(doc_root.path(), &nested.join("app.css")));
    }

    #[test]
    fn containment_allows_paths_that_do_not_exist() {
        let doc_root = tempfile::tempdir().expect("create doc root");

        // A 404 is the caller's job; nothing is on disk to leak here.
        assert!(is_within_doc_root(
            doc_root.path(),
            &doc_root.path().join("missing.html")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn containment_rejects_symlinks_leaving_the_doc_root() {
        let doc_root = tempfile::tempdir().expect("create doc root");
        let outside = tempfile::tempdir().expect("create outside dir");
        std::fs::write(outside.path().join("wp-config.php"), "<?php $pw = 'x';")
            .expect("write secret");

        let link = doc_root.path().join("escape");
        std::os::unix::fs::symlink(outside.path(), &link).expect("create symlink");

        assert!(!is_within_doc_root(
            doc_root.path(),
            &link.join("wp-config.php")
        ));
    }

    #[tokio::test]
    async fn read_error_page_reads_a_regular_file() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let page = dir.path().join("404.html");
        std::fs::write(&page, "<h1>gone</h1>").expect("write page");

        let body = read_error_page(&page).await.expect("read page");
        assert_eq!(body, b"<h1>gone</h1>");
    }

    #[tokio::test]
    async fn read_error_page_rejects_a_missing_file() {
        let dir = tempfile::tempdir().expect("create temp dir");

        assert!(read_error_page(&dir.path().join("nope.html"))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn read_error_page_rejects_a_directory() {
        let dir = tempfile::tempdir().expect("create temp dir");

        assert!(read_error_page(dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn read_error_page_rejects_an_oversized_file() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let page = dir.path().join("500.html");
        std::fs::write(&page, vec![b'x'; MAX_ERROR_PAGE_BYTES as usize + 1]).expect("write page");

        assert!(read_error_page(&page).await.is_err());
    }
}

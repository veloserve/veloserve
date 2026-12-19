//! PHP Integration Module
//!
//! VeloServe supports two PHP execution modes:
//!
//! ## 1. CGI Mode (Default)
//!
//! Uses `php-cgi` binary with process pooling. Simple and portable.
//! ```bash
//! cargo build --release
//! ./veloserve --config veloserve.toml
//! ```
//!
//! ## 2. Embedded SAPI Mode
//!
//! Links directly against `libphp.so` for maximum performance.
//! PHP runs inside VeloServe - no process spawning!
//! ```bash
//! # Install PHP embed library
//! sudo apt install php-dev libphp-embed
//!
//! # Build with embedded PHP
//! cargo build --release --features php-embed
//! ./veloserve --config veloserve.toml
//! ```
//!
//! ## CGI Environment Variables
//!
//! Both modes set all standard CGI environment variables:
//! - `SCRIPT_FILENAME`: Absolute path to the PHP script
//! - `SCRIPT_NAME`: URI path to the script
//! - `PATH_INFO`: Additional path after the script name
//! - `PATH_TRANSLATED`: Absolute path translation of PATH_INFO
//! - `DOCUMENT_ROOT`: Document root directory
//! - `REQUEST_URI`: Original request URI
//! - `QUERY_STRING`: Query parameters
//!
//! ## Clean URL Support
//!
//! Supports clean URLs like WordPress/Laravel:
//! - `/blog/post/123` → `index.php` with `PATH_INFO=/blog/post/123`
//! - `/api.php/users/1` → `api.php` with `PATH_INFO=/users/1`

// FFI bindings for PHP embed
#[cfg(feature = "php-embed")]
pub mod ffi;

// SAPI module for embedded PHP
pub mod sapi;

use crate::config::{PhpConfig, PhpMode};
use crate::php::sapi::PhpResponse;
use anyhow::{anyhow, Result};
use hyper::http::request::Parts;
use hyper::Request;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

/// Metadata about the client connection a request arrived on.
///
/// The listener knows the peer address and whether TLS was terminated for the
/// connection; the CGI environment needs both. This carries them from
/// `server::handle_request` down to the CGI/SAPI environment builders.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionInfo {
    /// Peer address of the TCP connection the request arrived on
    pub remote_addr: SocketAddr,

    /// Whether the connection was accepted by the TLS listener
    pub is_https: bool,
}

impl ConnectionInfo {
    /// Connection metadata for a request accepted on `remote_addr`
    pub fn new(remote_addr: SocketAddr, is_https: bool) -> Self {
        Self {
            remote_addr,
            is_https,
        }
    }

    /// Client IP as PHP should see it in `REMOTE_ADDR`
    ///
    /// A dual-stack listener reports IPv4 peers as IPv4-mapped IPv6
    /// (`::ffff:203.0.113.7`), which PHP code comparing against IPv4
    /// allowlists does not recognise. Unmap those back to plain IPv4.
    fn remote_ip(&self) -> String {
        self.remote_addr.ip().to_canonical().to_string()
    }
}

impl Default for ConnectionInfo {
    /// Loopback over plain HTTP — for callers with no real connection
    /// (tests and the `execute_simple` path).
    fn default() -> Self {
        Self {
            remote_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            is_https: false,
        }
    }
}

/// PHP worker pool for executing PHP scripts
pub struct PhpPool {
    /// Pool configuration
    config: PhpConfig,

    /// Execution mode
    mode: PhpMode,

    /// Path to PHP binary
    php_binary: PathBuf,

    /// Number of active workers
    active_workers: AtomicUsize,

    /// Request semaphore (limits concurrent PHP executions)
    semaphore: Arc<Semaphore>,

    /// Is the pool running
    running: AtomicBool,

    /// Is PHP actually available (binary found and working)
    available: AtomicBool,

    /// PHP version string
    php_version: Mutex<Option<String>>,

    /// Embedded PHP runtime (when using php-embed)
    #[cfg(feature = "php-embed")]
    embed_sapi: Mutex<Option<sapi::PhpSapi>>,
}

impl PhpPool {
    /// Create a new PHP worker pool
    pub fn new(config: &PhpConfig) -> Self {
        let php_binary = config
            .binary_path
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| find_php_binary(&config.version));

        info!("PHP binary: {:?}", php_binary);

        Self {
            config: config.clone(),
            mode: config.mode.clone(),
            php_binary,
            active_workers: AtomicUsize::new(0),
            semaphore: Arc::new(Semaphore::new(config.workers)),
            running: AtomicBool::new(false),
            available: AtomicBool::new(false),
            php_version: Mutex::new(None),
            #[cfg(feature = "php-embed")]
            embed_sapi: Mutex::new(None),
        }
    }

    /// Check if PHP is available and working
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }

    /// Start the PHP worker pool
    pub async fn start(&self) -> Result<()> {
        if !self.config.enable {
            info!("PHP support disabled in configuration");
            self.available.store(false, Ordering::SeqCst);
            return Ok(());
        }

        match self.mode {
            PhpMode::Embed => {
                #[cfg(feature = "php-embed")]
                {
                    let mut sapi = sapi::PhpSapi::new();

                    // Build embed configuration from PhpConfig
                    let embed_config = sapi::PhpEmbedConfig {
                        stack_limit: self.config.embed_stack_limit.clone(),
                        error_log: self.config.error_log.clone(),
                        display_errors: self.config.display_errors,
                        ini_settings: self.config.ini_settings.clone(),
                    };

                    match sapi.initialize(embed_config) {
                        Ok(_) => {
                            info!("PHP embed mode enabled");
                            *self.embed_sapi.lock() = Some(sapi);
                            *self.php_version.lock() = Some("embed".to_string());
                            self.available.store(true, Ordering::SeqCst);
                            self.running.store(true, Ordering::SeqCst);
                            return Ok(());
                        }
                        Err(e) => {
                            warn!("PHP embed initialization failed: {}", e);
                            self.available.store(false, Ordering::SeqCst);
                            return Ok(());
                        }
                    }
                }
                #[cfg(not(feature = "php-embed"))]
                {
                    warn!("PHP embed mode requested but php-embed feature is not compiled in");
                    self.available.store(false, Ordering::SeqCst);
                    return Ok(());
                }
            }
            PhpMode::Socket => {
                // vephp mode: connect to external persistent PHP worker via Unix socket
                let socket_path = &self.config.socket_path;
                info!("PHP socket mode: connecting to vephp at {}", socket_path);

                if std::path::Path::new(socket_path).exists() {
                    info!("vephp socket found at {}", socket_path);
                    *self.php_version.lock() = Some(format!("vephp ({})", socket_path));
                    self.available.store(true, Ordering::SeqCst);
                } else {
                    warn!(
                        "vephp socket not found at {}. Start vephp first: vephp -s {} --docroot <document root>",
                        socket_path, socket_path
                    );
                    self.available.store(false, Ordering::SeqCst);
                    return Ok(());
                }
            }
            PhpMode::Cgi => {
                // Verify PHP binary exists
                if !self.php_binary.exists()
                    && self.php_binary.to_str() != Some("php")
                    && self.php_binary.to_str() != Some("php-cgi")
                {
                    warn!(
                        "PHP binary not found at {:?}, PHP support disabled",
                        self.php_binary
                    );
                    self.available.store(false, Ordering::SeqCst);
                    return Ok(());
                }

                // Test PHP installation
                match self.get_php_version().await {
                    Ok(version) => {
                        info!("PHP version: {}", version);
                        *self.php_version.lock() = Some(version);
                        self.available.store(true, Ordering::SeqCst);
                    }
                    Err(e) => {
                        warn!("PHP not working: {}, PHP support disabled", e);
                        self.available.store(false, Ordering::SeqCst);
                        return Ok(());
                    }
                }
            }
        }

        self.running.store(true, Ordering::SeqCst);

        info!(
            "PHP worker pool started with {} workers",
            self.config.workers
        );

        Ok(())
    }

    /// Execute a PHP script with full CGI environment (like Nginx + PHP-FPM)
    ///
    /// # Arguments
    /// * `script_path` - Absolute path to the PHP script
    /// * `req` - HTTP request
    /// * `doc_root` - Document root directory
    /// * `script_name` - URI path to the script (e.g., "/index.php")
    /// * `path_info` - Additional path info (e.g., "/blog/post/123")
    /// * `conn` - Metadata of the connection the request arrived on
    pub async fn execute_with_path_info(
        &self,
        script_path: &Path,
        req: &Request<hyper::body::Incoming>,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        conn: &ConnectionInfo,
    ) -> Result<String> {
        self.execute_with_body(
            script_path,
            req,
            doc_root,
            script_name,
            path_info,
            &[],
            conn,
        )
        .await
    }

    /// Execute a PHP script with full CGI environment and POST body
    ///
    /// # Arguments
    /// * `script_path` - Absolute path to the PHP script
    /// * `req` - HTTP request
    /// * `doc_root` - Document root directory
    /// * `script_name` - URI path to the script (e.g., "/index.php")
    /// * `path_info` - Additional path info (e.g., "/blog/post/123")
    /// * `body` - Request body (for POST/PUT requests)
    /// * `conn` - Metadata of the connection the request arrived on
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_with_body(
        &self,
        script_path: &Path,
        req: &Request<hyper::body::Incoming>,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<String> {
        if !self.is_available() {
            return Err(anyhow!("PHP support is not available"));
        }

        // Acquire semaphore permit (limits concurrent PHP processes)
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| anyhow!("Failed to acquire PHP worker permit"))?;

        self.active_workers.fetch_add(1, Ordering::SeqCst);
        let result = self
            .do_execute_with_body(
                script_path,
                req,
                doc_root,
                script_name,
                path_info,
                body,
                conn,
            )
            .await;
        self.active_workers.fetch_sub(1, Ordering::SeqCst);

        result
    }

    /// Execute a PHP script using request parts (for when body has been consumed)
    ///
    /// # Arguments
    /// * `script_path` - Absolute path to the PHP script
    /// * `req_parts` - HTTP request parts (headers, method, uri, etc.)
    /// * `doc_root` - Document root directory
    /// * `script_name` - URI path to the script (e.g., "/index.php")
    /// * `path_info` - Additional path info (e.g., "/blog/post/123")
    /// * `body` - Request body (for POST/PUT requests)
    /// * `conn` - Metadata of the connection the request arrived on
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_cgi(
        &self,
        script_path: &Path,
        req_parts: &hyper::http::request::Parts,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<Vec<u8>> {
        if !self.is_available() {
            return Err(anyhow!("PHP support is not available"));
        }

        if self.mode != PhpMode::Cgi && self.mode != PhpMode::Socket {
            return Err(anyhow!("PHP pool not in CGI/Socket mode"));
        }

        // Acquire semaphore permit (limits concurrent PHP processes)
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| anyhow!("Failed to acquire PHP worker permit"))?;

        self.active_workers.fetch_add(1, Ordering::SeqCst);
        let result = if self.mode == PhpMode::Socket {
            self.do_execute_socket(
                script_path,
                req_parts,
                doc_root,
                script_name,
                path_info,
                body,
                conn,
            )
            .await
        } else {
            self.do_execute_cgi(
                script_path,
                req_parts,
                doc_root,
                script_name,
                path_info,
                body,
                conn,
            )
            .await
        };
        self.active_workers.fetch_sub(1, Ordering::SeqCst);

        result
    }

    /// Run a script through the vephp worker on `[php] socket_path`.
    ///
    /// The request carries the same CGI environment and body that CGI mode
    /// hands php-cgi directly; vephp validates the script against its
    /// `--docroot` sandbox, runs php-cgi as its own user, and returns php-cgi's
    /// raw output, which the caller parses exactly as in CGI mode.
    #[allow(clippy::too_many_arguments)]
    async fn do_execute_socket(
        &self,
        script_path: &Path,
        req_parts: &hyper::http::request::Parts,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<Vec<u8>> {
        use crate::vephp_protocol::{
            read_frame_async, write_frame_async, PhpRequest as VephpRequest,
            PhpResponse as VephpResponse,
        };

        let mut env = build_cgi_env_from_parts(
            req_parts,
            script_path,
            doc_root,
            script_name,
            path_info,
            conn,
        );
        if !body.is_empty() {
            env.insert("CONTENT_LENGTH".to_string(), body.len().to_string());
        }

        let mut request = VephpRequest::execute(script_path.to_path_buf());
        request.method = req_parts.method.to_string();
        request.uri = req_parts.uri.to_string();
        request.document_root = doc_root.to_path_buf();
        request.remote_addr = conn.remote_ip();
        request.server_vars = env;
        request.body = body.to_vec();
        request.timeout_secs = u32::try_from(self.config.max_execution_time).unwrap_or(u32::MAX);

        let payload = postcard::to_stdvec(&request)
            .map_err(|e| anyhow!("Failed to encode vephp request: {}", e))?;
        let socket_path = &self.config.socket_path;

        // One bound over connect, send and receive: execution time, plus up to
        // 10s vephp may hold the request waiting for a free worker slot, plus
        // slack. vephp enforces its own limits too, but a wedged worker must
        // not hold this request forever.
        let exchange = async {
            let mut stream = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|e| anyhow!("Failed to connect to vephp at {}: {}", socket_path, e))?;
            write_frame_async(&mut stream, &payload)
                .await
                .map_err(|e| anyhow!("Failed to send request to vephp: {}", e))?;
            read_frame_async(&mut stream)
                .await
                .map_err(|e| anyhow!("Failed to read vephp response: {}", e))?
                .ok_or_else(|| anyhow!("vephp closed the connection without responding"))
        };
        let limit = std::time::Duration::from_secs(self.config.max_execution_time.max(1) + 15);
        let frame = tokio::time::timeout(limit, exchange)
            .await
            .map_err(|_| anyhow!("vephp did not respond within {}s", limit.as_secs()))??;

        let response: VephpResponse = postcard::from_bytes(&frame).map_err(|e| {
            anyhow!(
                "Failed to decode vephp response, is vephp from the same release? {}",
                e
            )
        })?;

        if !response.stderr.trim().is_empty() && response.success {
            warn!("PHP stderr (vephp): {}", response.stderr.trim());
        }

        if response.success {
            Ok(response.body)
        } else {
            Err(anyhow!(
                "vephp returned {}: {}",
                response.status_code,
                response
                    .error
                    .unwrap_or_else(|| "unknown error".to_string())
            ))
        }
    }

    /// Execute a PHP script (simple mode - for backward compatibility)
    pub async fn execute(
        &self,
        script_path: &Path,
        req: &Request<hyper::body::Incoming>,
        conn: &ConnectionInfo,
    ) -> Result<String> {
        let script_name = req.uri().path();
        let doc_root = script_path.parent().unwrap_or(Path::new("/"));
        self.execute_with_path_info(script_path, req, doc_root, script_name, "", conn)
            .await
    }

    /// Execute a PHP script with minimal parameters
    pub async fn execute_simple(&self, script_path: &Path) -> Result<String> {
        if !self.is_available() {
            return Err(anyhow!("PHP support is not available"));
        }
        if self.mode != PhpMode::Cgi && self.mode != PhpMode::Socket {
            return Err(anyhow!("PHP pool not in CGI/Socket mode"));
        }

        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| anyhow!("Failed to acquire PHP worker permit"))?;

        self.active_workers.fetch_add(1, Ordering::SeqCst);
        let result = self.do_execute_simple(script_path).await;
        self.active_workers.fetch_sub(1, Ordering::SeqCst);

        result
    }

    /// Internal: Execute PHP with full CGI environment and request body
    #[allow(clippy::too_many_arguments)]
    async fn do_execute_with_body(
        &self,
        script_path: &Path,
        req: &Request<hyper::body::Incoming>,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<String> {
        debug!(
            "Executing PHP: {} (script_name={}, path_info={}, body_len={})",
            script_path.display(),
            script_name,
            path_info,
            body.len()
        );

        // Build CGI environment variables (like Nginx + PHP-FPM)
        let mut env = build_cgi_env(req, script_path, doc_root, script_name, path_info, conn);

        // Update CONTENT_LENGTH with actual body size (important for POST)
        if !body.is_empty() {
            env.insert("CONTENT_LENGTH".to_string(), body.len().to_string());
        }

        // Build command
        let mut cmd = Command::new(&self.php_binary);
        self.configure_php_command(&mut cmd);

        // Execute the PHP script directly
        cmd.arg(script_path);

        // Set working directory to script directory for relative includes
        if let Some(script_dir) = script_path.parent() {
            cmd.current_dir(script_dir);
        }

        // Set environment variables
        cmd.envs(&env);

        // Configure I/O - need stdin for POST data
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Spawn process
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow!("Failed to spawn PHP: {}", e))?;

        // Write POST body to stdin
        if !body.is_empty() {
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(body)
                    .await
                    .map_err(|e| anyhow!("Failed to write body to PHP stdin: {}", e))?;
            }
        } else if let Some(stdin) = child.stdin.take() {
            drop(stdin);
        }

        // Wait for completion with timeout
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(self.config.max_execution_time),
            child.wait_with_output(),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "PHP script execution timed out after {}s",
                self.config.max_execution_time
            )
        })?
        .map_err(|e| anyhow!("Failed to execute PHP script: {}", e))?;

        // Log any errors
        if !output.stderr.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                warn!("PHP stderr: {}", stderr.trim());
            }
        }

        // Check exit status but still return output if we have it
        if !output.status.success() && output.stdout.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!("PHP script failed: {}", stderr));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Internal: Execute PHP using request parts
    #[allow(clippy::too_many_arguments)]
    async fn do_execute_cgi(
        &self,
        script_path: &Path,
        req_parts: &hyper::http::request::Parts,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<Vec<u8>> {
        debug!(
            "Executing PHP CGI: {} (script_name={}, path_info={}, body_len={})",
            script_path.display(),
            script_name,
            path_info,
            body.len()
        );

        // Build CGI environment variables
        let mut env = build_cgi_env_from_parts(
            req_parts,
            script_path,
            doc_root,
            script_name,
            path_info,
            conn,
        );

        // Update CONTENT_LENGTH with actual body size (important for POST)
        if !body.is_empty() {
            env.insert("CONTENT_LENGTH".to_string(), body.len().to_string());
        }

        // Build command
        let mut cmd = Command::new(&self.php_binary);
        self.configure_php_command(&mut cmd);

        // Execute the PHP script directly
        cmd.arg(script_path);

        // Set working directory to script directory for relative includes
        if let Some(script_dir) = script_path.parent() {
            cmd.current_dir(script_dir);
        }

        // Set environment variables
        cmd.envs(&env);

        // Configure I/O - need stdin for POST data
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Spawn process
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow!("Failed to spawn PHP: {}", e))?;

        // Write POST body to stdin
        if !body.is_empty() {
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(body)
                    .await
                    .map_err(|e| anyhow!("Failed to write body to PHP stdin: {}", e))?;
            }
        } else if let Some(stdin) = child.stdin.take() {
            drop(stdin);
        }

        // Wait for completion with timeout
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(self.config.max_execution_time),
            child.wait_with_output(),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "PHP script execution timed out after {}s",
                self.config.max_execution_time
            )
        })?
        .map_err(|e| anyhow!("Failed to execute PHP script: {}", e))?;

        // Log any errors
        if !output.stderr.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                warn!("PHP stderr: {}", stderr.trim());
            }
        }

        // Check exit status but still return output if we have it
        if !output.status.success() && output.stdout.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!("PHP script failed: {}", stderr));
        }

        Ok(output.stdout)
    }

    /// Internal: Execute PHP with minimal environment
    async fn do_execute_simple(&self, script_path: &Path) -> Result<String> {
        let mut cmd = Command::new(&self.php_binary);
        self.configure_php_command(&mut cmd);
        cmd.arg(script_path);

        if let Some(parent) = script_path.parent() {
            cmd.current_dir(parent);
        }

        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let output = tokio::time::timeout(
            std::time::Duration::from_secs(self.config.max_execution_time),
            cmd.output(),
        )
        .await
        .map_err(|_| anyhow!("PHP script execution timed out"))?
        .map_err(|e| anyhow!("Failed to execute PHP: {}", e))?;

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Configure PHP command with standard settings
    fn configure_php_command(&self, cmd: &mut Command) {
        // A request future is dropped when `[server] request_timeout` or the
        // `max_execution_time` guard below fires. Without this the php-cgi
        // child keeps running after its worker permit is released, so slow
        // requests could stack up PHP processes without bound.
        cmd.kill_on_drop(true);

        // Memory limit
        cmd.arg("-d")
            .arg(format!("memory_limit={}", self.config.memory_limit));

        // Execution time
        cmd.arg("-d").arg(format!(
            "max_execution_time={}",
            self.config.max_execution_time
        ));

        // Security settings
        cmd.arg("-d").arg("expose_php=Off");

        // Error display settings
        if self.config.display_errors {
            cmd.arg("-d").arg("display_errors=On");
        } else {
            cmd.arg("-d").arg("display_errors=Off");
        }

        // Error logging
        cmd.arg("-d").arg("log_errors=On");
        if let Some(ref error_log) = self.config.error_log {
            cmd.arg("-d").arg(format!("error_log={}", error_log));
        }

        // Add custom ini settings
        for setting in &self.config.ini_settings {
            cmd.arg("-d").arg(setting);
        }
    }

    /// Get PHP version string
    async fn get_php_version(&self) -> Result<String> {
        let output = Command::new(&self.php_binary)
            .arg("-v")
            .output()
            .await
            .map_err(|e| anyhow!("Failed to execute PHP: {}", e))?;

        if !output.status.success() {
            return Err(anyhow!("PHP version check failed"));
        }

        let version = String::from_utf8_lossy(&output.stdout);
        let first_line = version.lines().next().unwrap_or("Unknown");
        Ok(first_line.to_string())
    }

    /// Get pool statistics
    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.config.enable,
            "available": self.available.load(Ordering::SeqCst),
            "running": self.running.load(Ordering::SeqCst),
            "mode": format!("{:?}", self.mode),
            "version": self.php_version.lock().clone(),
            "max_workers": self.config.workers,
            "active_workers": self.active_workers.load(Ordering::SeqCst),
            "memory_limit": self.config.memory_limit,
            "max_execution_time": self.config.max_execution_time,
        })
    }

    /// Returns true if embed mode is configured
    pub fn is_embed_mode(&self) -> bool {
        self.mode == PhpMode::Embed
    }

    /// Execute using embedded PHP SAPI (only when compiled with php-embed)
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_embed(
        &self,
        script_path: &Path,
        req_parts: &Parts,
        doc_root: &Path,
        script_name: &str,
        path_info: &str,
        body: &[u8],
        conn: &ConnectionInfo,
    ) -> Result<PhpResponse> {
        if self.mode != PhpMode::Embed {
            return Err(anyhow!("PHP pool not in embed mode"));
        }

        if !self.is_available() {
            return Err(anyhow!("PHP support is not available"));
        }

        #[cfg(not(feature = "php-embed"))]
        {
            // Only the embedded build uses these.
            let _ = (script_path, req_parts, doc_root, script_name);
            let _ = (path_info, body, conn);
            Err(anyhow!("php-embed feature not compiled"))
        }

        #[cfg(feature = "php-embed")]
        {
            let _permit = self
                .semaphore
                .acquire()
                .await
                .map_err(|_| anyhow!("Failed to acquire PHP worker permit"))?;

            // Build CGI-like environment for $_SERVER
            let mut server_vars = build_cgi_env_from_parts(
                req_parts,
                script_path,
                doc_root,
                script_name,
                path_info,
                conn,
            );

            if !body.is_empty() {
                server_vars.insert("CONTENT_LENGTH".to_string(), body.len().to_string());
            }

            // Build GET vars map (simple parse without percent-decoding)
            let mut get_vars = HashMap::new();
            if let Some(query) = req_parts.uri.query() {
                for pair in query.split('&') {
                    if pair.is_empty() {
                        continue;
                    }
                    let mut it = pair.splitn(2, '=');
                    if let Some(k) = it.next() {
                        let v = it.next().unwrap_or("");
                        get_vars.insert(k.to_string(), v.to_string());
                    }
                }
            }

            // Headers map
            let mut headers = HashMap::new();
            for (name, value) in &req_parts.headers {
                if let Ok(v) = value.to_str() {
                    headers.insert(name.to_string(), v.to_string());
                }
            }

            let guard = self.embed_sapi.lock();
            let sapi = guard
                .as_ref()
                .ok_or_else(|| anyhow!("Embedded PHP SAPI not initialized"))?;

            sapi.execute_script(script_path, &server_vars, &get_vars, body, &headers)
                .map_err(|e| anyhow!(e))
        }
    }
}

/// Whether VeloServe and vephp run this file: `.php` or `.phtml`.
pub fn is_php_script(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("php") || ext.eq_ignore_ascii_case("phtml"))
}

/// Find PHP binary on the system.
///
/// Search order:
/// 1. Version-specific system paths (`/usr/bin/php8.3`, etc.)
/// 2. cPanel EA-PHP paths (`/opt/cpanel/ea-phpXX/root/usr/bin/php-cgi`) - newest first
/// 3. CloudLinux alt-php paths (`/opt/alt/phpXX/usr/bin/php-cgi`)
/// 4. Common system paths (`/usr/bin/php-cgi`, `/usr/bin/php`)
fn find_php_binary(preferred_version: &str) -> PathBuf {
    let ver_nodot = preferred_version.replace('.', "");

    // Version-specific system paths
    let version_paths = [
        format!("/usr/bin/php-cgi{}", preferred_version),
        format!("/usr/bin/php{}", preferred_version),
        format!("/usr/local/bin/php{}", preferred_version),
        format!("/usr/bin/php{}", ver_nodot),
    ];

    for path in &version_paths {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }

    // cPanel EA-PHP: preferred version first, then scan newest to oldest
    let ea_preferred = format!("/opt/cpanel/ea-php{}/root/usr/bin/php-cgi", ver_nodot);
    if PathBuf::from(&ea_preferred).exists() {
        info!("Using cPanel EA-PHP: {}", ea_preferred);
        return PathBuf::from(ea_preferred);
    }

    let php_versions = ["84", "83", "82", "81", "80", "74", "73", "72"];
    for ver in &php_versions {
        let ea_path = format!("/opt/cpanel/ea-php{}/root/usr/bin/php-cgi", ver);
        if PathBuf::from(&ea_path).exists() {
            info!("Using cPanel EA-PHP {}: {}", ver, ea_path);
            return PathBuf::from(ea_path);
        }
    }

    // CloudLinux alt-php
    for ver in &php_versions {
        let alt_path = format!("/opt/alt/php{}/usr/bin/php-cgi", ver);
        if PathBuf::from(&alt_path).exists() {
            info!("Using CloudLinux alt-PHP {}: {}", ver, alt_path);
            return PathBuf::from(alt_path);
        }
    }

    // Common system paths
    let common_paths = [
        "/usr/bin/php-cgi",
        "/usr/bin/php",
        "/usr/local/bin/php-cgi",
        "/usr/local/bin/php",
        "/opt/php/bin/php",
        "/opt/homebrew/bin/php",
    ];

    for path in &common_paths {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }

    PathBuf::from("php-cgi")
}

/// Build CGI environment from request parts (used when body has been consumed)
fn build_cgi_env_from_parts(
    parts: &hyper::http::request::Parts,
    script_path: &Path,
    doc_root: &Path,
    script_name: &str,
    path_info: &str,
    conn: &ConnectionInfo,
) -> HashMap<String, String> {
    let mut env = HashMap::new();

    // === CGI/1.1 Standard Variables (RFC 3875) ===

    env.insert("GATEWAY_INTERFACE".to_string(), "CGI/1.1".to_string());
    env.insert(
        "SERVER_PROTOCOL".to_string(),
        format!("{:?}", parts.version),
    );
    env.insert(
        "SERVER_SOFTWARE".to_string(),
        format!("VeloServe/{}", crate::VERSION),
    );

    // Request method
    env.insert("REQUEST_METHOD".to_string(), parts.method.to_string());

    // Request URI (original, includes query string)
    env.insert("REQUEST_URI".to_string(), parts.uri.to_string());

    // Script name (URI path to the PHP script)
    env.insert("SCRIPT_NAME".to_string(), script_name.to_string());

    // Script filename (absolute filesystem path)
    env.insert(
        "SCRIPT_FILENAME".to_string(),
        script_path.to_string_lossy().to_string(),
    );

    // Document root
    env.insert(
        "DOCUMENT_ROOT".to_string(),
        doc_root.to_string_lossy().to_string(),
    );

    // Query string
    env.insert(
        "QUERY_STRING".to_string(),
        parts.uri.query().unwrap_or("").to_string(),
    );

    // === PATH_INFO support (for clean URLs) ===
    if !path_info.is_empty() {
        env.insert("PATH_INFO".to_string(), path_info.to_string());
        let path_translated = doc_root.join(path_info.trim_start_matches('/'));
        env.insert(
            "PATH_TRANSLATED".to_string(),
            path_translated.to_string_lossy().to_string(),
        );
    }

    // === Server identification ===
    let default_port = default_server_port(conn);
    if let Some(host) = parts.headers.get("host") {
        if let Ok(host_str) = host.to_str() {
            let host_parts: Vec<&str> = host_str.split(':').collect();
            env.insert("SERVER_NAME".to_string(), host_parts[0].to_string());
            env.insert("HTTP_HOST".to_string(), host_str.to_string());

            if host_parts.len() > 1 {
                env.insert("SERVER_PORT".to_string(), host_parts[1].to_string());
            } else {
                env.insert("SERVER_PORT".to_string(), default_port.to_string());
            }
        }
    } else {
        env.insert("SERVER_NAME".to_string(), "localhost".to_string());
        env.insert("SERVER_PORT".to_string(), default_port.to_string());
    }

    // === Content headers ===
    if let Some(ct) = parts.headers.get("content-type") {
        if let Ok(v) = ct.to_str() {
            env.insert("CONTENT_TYPE".to_string(), v.to_string());
        }
    }

    if let Some(cl) = parts.headers.get("content-length") {
        if let Ok(v) = cl.to_str() {
            env.insert("CONTENT_LENGTH".to_string(), v.to_string());
        }
    }

    // === HTTP headers (converted to HTTP_* format) ===
    for (name, value) in &parts.headers {
        if name == "content-type" || name == "content-length" {
            continue;
        }

        let env_name = format!("HTTP_{}", name.as_str().to_uppercase().replace('-', "_"));

        if let Ok(v) = value.to_str() {
            env.insert(env_name, v.to_string());
        }
    }

    // === PHP-specific variables ===
    env.insert("REDIRECT_STATUS".to_string(), "200".to_string());
    env.insert("PHP_SELF".to_string(), script_name.to_string());
    insert_connection_env(&mut env, conn);

    env
}

/// Port to report in `SERVER_PORT` when the Host header carries no explicit port
fn default_server_port(conn: &ConnectionInfo) -> u16 {
    if conn.is_https {
        443
    } else {
        80
    }
}

/// Insert the CGI variables that describe the client connection.
///
/// `HTTPS` and `REMOTE_ADDR` come from the accepted connection only. Forwarding
/// headers (`X-Forwarded-For`, `X-Forwarded-Proto`, `X-Real-IP`) are
/// deliberately **not** honoured: VeloServe has no trusted-proxy configuration,
/// so trusting them would let any client choose its own `REMOTE_ADDR` and
/// defeat every IP-based rate limit and allowlist behind it. They still reach
/// PHP as ordinary `HTTP_*` variables, so an application fronted by a proxy it
/// controls can apply its own trust policy.
fn insert_connection_env(env: &mut HashMap<String, String>, conn: &ConnectionInfo) {
    // WordPress `is_ssl()` and friends test for "on"; "off" is the documented
    // value for a plain connection.
    env.insert(
        "HTTPS".to_string(),
        if conn.is_https { "on" } else { "off" }.to_string(),
    );
    env.insert("REMOTE_ADDR".to_string(), conn.remote_ip());
    env.insert(
        "REMOTE_PORT".to_string(),
        conn.remote_addr.port().to_string(),
    );
}

/// Build CGI environment variables (like Nginx + PHP-FPM)
///
/// This creates all standard CGI environment variables as specified in RFC 3875
/// and as implemented by Nginx with PHP-FPM.
fn build_cgi_env(
    req: &Request<hyper::body::Incoming>,
    script_path: &Path,
    doc_root: &Path,
    script_name: &str,
    path_info: &str,
    conn: &ConnectionInfo,
) -> HashMap<String, String> {
    let mut env = HashMap::new();

    // === CGI/1.1 Standard Variables (RFC 3875) ===

    env.insert("GATEWAY_INTERFACE".to_string(), "CGI/1.1".to_string());
    env.insert(
        "SERVER_PROTOCOL".to_string(),
        format!("{:?}", req.version()),
    );
    env.insert(
        "SERVER_SOFTWARE".to_string(),
        format!("VeloServe/{}", crate::VERSION),
    );

    // Request method
    env.insert("REQUEST_METHOD".to_string(), req.method().to_string());

    // Request URI (original, includes query string)
    env.insert("REQUEST_URI".to_string(), req.uri().to_string());

    // Script name (URI path to the PHP script)
    env.insert("SCRIPT_NAME".to_string(), script_name.to_string());

    // Script filename (absolute filesystem path)
    env.insert(
        "SCRIPT_FILENAME".to_string(),
        script_path.to_string_lossy().to_string(),
    );

    // Document root
    env.insert(
        "DOCUMENT_ROOT".to_string(),
        doc_root.to_string_lossy().to_string(),
    );

    // Query string
    env.insert(
        "QUERY_STRING".to_string(),
        req.uri().query().unwrap_or("").to_string(),
    );

    // === PATH_INFO support (for clean URLs) ===
    // This is crucial for WordPress, Laravel, and other frameworks

    if !path_info.is_empty() {
        env.insert("PATH_INFO".to_string(), path_info.to_string());

        // PATH_TRANSLATED: Document root + PATH_INFO
        let path_translated = doc_root.join(path_info.trim_start_matches('/'));
        env.insert(
            "PATH_TRANSLATED".to_string(),
            path_translated.to_string_lossy().to_string(),
        );
    }

    // === Server identification ===

    // Extract host and port from Host header
    let default_port = default_server_port(conn);
    if let Some(host) = req.headers().get("host") {
        if let Ok(host_str) = host.to_str() {
            let parts: Vec<&str> = host_str.split(':').collect();
            env.insert("SERVER_NAME".to_string(), parts[0].to_string());
            env.insert("HTTP_HOST".to_string(), host_str.to_string());

            if parts.len() > 1 {
                env.insert("SERVER_PORT".to_string(), parts[1].to_string());
            } else {
                env.insert("SERVER_PORT".to_string(), default_port.to_string());
            }
        }
    } else {
        env.insert("SERVER_NAME".to_string(), "localhost".to_string());
        env.insert("SERVER_PORT".to_string(), default_port.to_string());
    }

    // === Content headers ===

    if let Some(ct) = req.headers().get("content-type") {
        if let Ok(v) = ct.to_str() {
            env.insert("CONTENT_TYPE".to_string(), v.to_string());
        }
    }

    if let Some(cl) = req.headers().get("content-length") {
        if let Ok(v) = cl.to_str() {
            env.insert("CONTENT_LENGTH".to_string(), v.to_string());
        }
    }

    // === HTTP headers (converted to HTTP_* format) ===

    for (name, value) in req.headers() {
        // Skip content-type and content-length (already handled)
        if name == "content-type" || name == "content-length" {
            continue;
        }

        let env_name = format!("HTTP_{}", name.as_str().to_uppercase().replace('-', "_"));

        if let Ok(v) = value.to_str() {
            env.insert(env_name, v.to_string());
        }
    }

    // === PHP-specific variables ===

    // Required for PHP-CGI to process the request
    env.insert("REDIRECT_STATUS".to_string(), "200".to_string());

    // PHP_SELF - same as SCRIPT_NAME for direct requests
    env.insert("PHP_SELF".to_string(), script_name.to_string());

    // HTTPS indicator and peer address, from the accepted connection
    insert_connection_env(&mut env, conn);

    env
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: dropping a request future (request_timeout) must not leave
    /// its php-cgi child running.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_php_child_is_killed_when_the_request_is_dropped() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("php.pid");
        let fake_php = dir.path().join("php-cgi");
        std::fs::write(
            &fake_php,
            format!(
                "#!/bin/sh\necho $$ > {}\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_php, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = dir.path().join("slow.php");
        std::fs::write(&script, "<?php sleep(30);").unwrap();

        let config = PhpConfig {
            binary_path: Some(fake_php.to_string_lossy().into_owned()),
            max_execution_time: 60,
            ..PhpConfig::default()
        };
        let pool = PhpPool::new(&config);

        // Stand-in for request_timeout: abandon the execution part-way.
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            pool.do_execute_simple(&script),
        )
        .await;

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("fake php-cgi started")
            .trim()
            .parse()
            .unwrap();

        // Killed means gone, or a zombie awaiting reaping; never still sleeping.
        let mut alive = true;
        for _ in 0..50 {
            match std::fs::read_to_string(format!("/proc/{}/stat", pid)) {
                Err(_) => alive = false,
                Ok(stat) => alive = !stat.contains(") Z "),
            }
            if !alive {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!alive, "php-cgi child {} outlived its dropped request", pid);
    }

    #[test]
    fn test_find_php_binary() {
        let path = find_php_binary("8.2");
        assert!(!path.as_os_str().is_empty());
    }

    /// Build the CGI environment for a GET request to `host`, as if it had been
    /// accepted on `conn`.
    fn cgi_env_for(host: &str, conn: &ConnectionInfo) -> HashMap<String, String> {
        cgi_env_with_headers(host, conn, &[])
    }

    fn cgi_env_with_headers(
        host: &str,
        conn: &ConnectionInfo,
        headers: &[(&str, &str)],
    ) -> HashMap<String, String> {
        let mut builder = Request::builder()
            .method("GET")
            .uri("/index.php")
            .header("host", host);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let (parts, _) = builder.body(()).expect("valid test request").into_parts();

        build_cgi_env_from_parts(
            &parts,
            Path::new("/var/www/html/index.php"),
            Path::new("/var/www/html"),
            "/index.php",
            "",
            conn,
        )
    }

    fn peer(addr: &str) -> ConnectionInfo {
        ConnectionInfo::new(addr.parse().expect("valid socket address"), false)
    }

    fn tls_peer(addr: &str) -> ConnectionInfo {
        ConnectionInfo::new(addr.parse().expect("valid socket address"), true)
    }

    #[test]
    fn test_cgi_env_path_info() {
        let (parts, _) = Request::builder()
            .method("GET")
            .uri("/index.php/blog/post/123")
            .header("host", "example.com")
            .body(())
            .expect("valid test request")
            .into_parts();

        let env = build_cgi_env_from_parts(
            &parts,
            Path::new("/var/www/html/index.php"),
            Path::new("/var/www/html"),
            "/index.php",
            "/blog/post/123",
            &ConnectionInfo::default(),
        );

        assert_eq!(
            env.get("PATH_INFO").map(String::as_str),
            Some("/blog/post/123")
        );
        assert_eq!(
            env.get("PATH_TRANSLATED").map(String::as_str),
            Some("/var/www/html/blog/post/123")
        );
        assert_eq!(
            env.get("SCRIPT_NAME").map(String::as_str),
            Some("/index.php")
        );
    }

    #[test]
    fn test_cgi_env_plain_http_reports_real_peer() {
        let env = cgi_env_for("example.com", &peer("203.0.113.7:54321"));

        assert_eq!(env.get("HTTPS").map(String::as_str), Some("off"));
        assert_eq!(
            env.get("REMOTE_ADDR").map(String::as_str),
            Some("203.0.113.7")
        );
        assert_eq!(env.get("REMOTE_PORT").map(String::as_str), Some("54321"));
        assert_eq!(env.get("SERVER_PORT").map(String::as_str), Some("80"));
    }

    #[test]
    fn test_cgi_env_tls_connection_sets_https_on() {
        let env = cgi_env_for("example.com", &tls_peer("198.51.100.9:44300"));

        assert_eq!(env.get("HTTPS").map(String::as_str), Some("on"));
        assert_eq!(
            env.get("REMOTE_ADDR").map(String::as_str),
            Some("198.51.100.9")
        );
        assert_eq!(env.get("REMOTE_PORT").map(String::as_str), Some("44300"));
        // No port in the Host header, so SERVER_PORT falls back to the scheme default.
        assert_eq!(env.get("SERVER_PORT").map(String::as_str), Some("443"));
    }

    #[test]
    fn test_cgi_env_host_header_port_wins_over_scheme_default() {
        let env = cgi_env_for("example.com:8443", &tls_peer("198.51.100.9:44300"));

        assert_eq!(
            env.get("SERVER_NAME").map(String::as_str),
            Some("example.com")
        );
        assert_eq!(env.get("SERVER_PORT").map(String::as_str), Some("8443"));
    }

    #[test]
    fn test_cgi_env_unmaps_ipv4_mapped_peer() {
        // A dual-stack listener reports IPv4 peers in mapped form.
        let env = cgi_env_for("example.com", &peer("[::ffff:203.0.113.7]:54321"));

        assert_eq!(
            env.get("REMOTE_ADDR").map(String::as_str),
            Some("203.0.113.7")
        );
    }

    #[test]
    fn test_cgi_env_keeps_real_ipv6_peer() {
        let env = cgi_env_for("example.com", &peer("[2001:db8::1]:54321"));

        assert_eq!(
            env.get("REMOTE_ADDR").map(String::as_str),
            Some("2001:db8::1")
        );
    }

    #[test]
    fn test_cgi_env_ignores_forwarding_headers() {
        let env = cgi_env_with_headers(
            "example.com",
            &peer("203.0.113.7:54321"),
            &[
                ("x-forwarded-for", "10.0.0.1"),
                ("x-forwarded-proto", "https"),
                ("x-real-ip", "10.0.0.2"),
            ],
        );

        // Untrusted forwarding headers must not decide REMOTE_ADDR or HTTPS...
        assert_eq!(
            env.get("REMOTE_ADDR").map(String::as_str),
            Some("203.0.113.7")
        );
        assert_eq!(env.get("HTTPS").map(String::as_str), Some("off"));

        // ...but they still reach PHP as ordinary request headers.
        assert_eq!(
            env.get("HTTP_X_FORWARDED_FOR").map(String::as_str),
            Some("10.0.0.1")
        );
        assert_eq!(
            env.get("HTTP_X_FORWARDED_PROTO").map(String::as_str),
            Some("https")
        );
    }
}

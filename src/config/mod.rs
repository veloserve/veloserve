//! Configuration module for VeloServe
//!
//! Handles TOML-based configuration for the server.

mod listen;

pub use listen::ListenAddr;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

/// Environment override for the control-API token.
///
/// Read once: the process environment does not change while the server runs,
/// and `resolved_api_token` is consulted on every `/api/v1/*` request.
static API_TOKEN_ENV: Lazy<Option<String>> =
    Lazy::new(|| non_empty(std::env::var(API_TOKEN_ENV_VAR).ok()));

/// Environment variable holding an additional control-API token
pub const API_TOKEN_ENV_VAR: &str = "VELOSERVE_API_TOKEN";

/// Trim a configured value and treat blank as unset
fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("Failed to read configuration file: {0}")]
    IoError(#[from] std::io::Error),
    #[error("Failed to parse configuration: {0}")]
    ParseError(#[from] toml::de::Error),
    #[error("Invalid configuration: {0}")]
    ValidationError(String),
}

/// Main configuration structure
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// Server settings
    #[serde(default)]
    pub server: ServerConfig,

    /// PHP settings
    #[serde(default)]
    pub php: PhpConfig,

    /// Cache settings
    #[serde(default)]
    pub cache: CacheConfig,

    /// Control API settings
    #[serde(default)]
    pub api: ApiConfig,

    /// SSL/TLS settings
    #[serde(default)]
    pub ssl: Option<SslConfig>,

    /// Virtual hosts
    #[serde(default)]
    pub virtualhost: Vec<VirtualHostConfig>,
}

impl Config {
    /// Load configuration from a TOML file
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&contents)?;
        config.validate()?;
        Ok(config)
    }

    /// Load configuration from a string
    pub fn from_toml(contents: &str) -> Result<Self, ConfigError> {
        let config: Config = toml::from_str(contents)?;
        config.validate()?;
        Ok(config)
    }

    /// Defaults that serve `root` for every domain on `listen`.
    ///
    /// Nothing is cached, so changed files show up at once.
    pub fn for_directory(root: &Path, listen: ListenAddr) -> std::io::Result<Self> {
        // PHP gets this path, and needs it absolute.
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(std::io::Error::other("not a directory"));
        }

        let mut config = Config::default();
        config.server.listen = vec![listen];
        config.cache.enable = false;
        config.virtualhost = vec![VirtualHostConfig {
            domain: "*".to_string(),
            root: root.to_string_lossy().into_owned(),
            platform: None,
            ssl_certificate: None,
            ssl_certificate_key: None,
            cache: None,
            index: default_index_files(),
            error_pages: Default::default(),
        }];
        Ok(config)
    }

    /// Validate the configuration
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Validate server settings
        if self.server.max_connections == 0 {
            return Err(ConfigError::ValidationError(
                "max_connections must be greater than 0".to_string(),
            ));
        }

        if self.server.listen.is_empty() {
            return Err(ConfigError::ValidationError(
                "listen must name at least one address".to_string(),
            ));
        }
        // Each listener holds a connection slot while it waits, so with fewer
        // slots than listeners some would never accept anything.
        if self.server.max_connections < self.server.listen.len() {
            return Err(ConfigError::ValidationError(format!(
                "max_connections must be at least the number of listen addresses ({})",
                self.server.listen.len()
            )));
        }
        if self.server.unix_socket_mode_bits().is_none() {
            return Err(ConfigError::ValidationError(format!(
                "unix_socket_mode must be octal permissions such as \"0660\", got \"{}\"",
                self.server.unix_socket_mode
            )));
        }

        // A body cap that cannot be parsed would silently fall back to a
        // different limit than the operator wrote down, so refuse to start.
        match parse_byte_size(&self.server.max_body_size) {
            Some(0) | None => {
                return Err(ConfigError::ValidationError(format!(
                    "max_body_size must be a positive size such as \"100M\", got \"{}\"",
                    self.server.max_body_size
                )));
            }
            Some(_) => {}
        }

        // Validate PHP settings
        if self.php.workers == 0 {
            return Err(ConfigError::ValidationError(
                "php.workers must be greater than 0".to_string(),
            ));
        }

        // Validate SSL settings if enabled
        if let Some(ref ssl) = self.ssl {
            if ssl.cert.is_empty() || ssl.key.is_empty() {
                return Err(ConfigError::ValidationError(
                    "SSL cert and key paths must be specified".to_string(),
                ));
            }

            // `protocols` is a security setting. Accepting a value we cannot
            // apply would leave the operator believing a version is disabled
            // when it is not, so an unusable list refuses to start.
            ssl.protocol_versions()
                .map_err(ConfigError::ValidationError)?;
        }

        Ok(())
    }

    /// The site serving `host`: the first entry that names it or is `*`
    pub fn find_vhost(&self, host: &str) -> Option<&VirtualHostConfig> {
        self.virtualhost
            .iter()
            .find(|vhost| vhost.domain == host || vhost.domain == "*")
    }

    /// Get the number of worker threads
    pub fn worker_threads(&self) -> usize {
        match self.server.workers.as_str() {
            "auto" => num_cpus::get(),
            n => n.parse().unwrap_or_else(|_| num_cpus::get()),
        }
    }
}

/// Server configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// HTTP listen addresses: `IP:port` or `unix:/path`, one or a list
    #[serde(default = "default_listen", deserialize_with = "listen::one_or_many")]
    pub listen: Vec<ListenAddr>,

    /// Permissions of Unix sockets in `listen`, in octal
    #[serde(default = "default_unix_socket_mode")]
    pub unix_socket_mode: String,

    /// HTTPS listen address
    #[serde(default)]
    pub listen_ssl: Option<String>,

    /// Number of worker threads ("auto" or a number)
    #[serde(default = "default_workers")]
    pub workers: String,

    /// Maximum concurrent connections
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,

    /// Keep-alive timeout in seconds
    #[serde(default = "default_keepalive_timeout")]
    pub keepalive_timeout: u64,

    /// Request timeout in seconds
    #[serde(default = "default_request_timeout")]
    pub request_timeout: u64,

    /// Maximum request body size
    #[serde(default = "default_max_body_size")]
    pub max_body_size: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            unix_socket_mode: default_unix_socket_mode(),
            listen_ssl: None,
            workers: default_workers(),
            max_connections: default_max_connections(),
            keepalive_timeout: default_keepalive_timeout(),
            request_timeout: default_request_timeout(),
            max_body_size: default_max_body_size(),
        }
    }
}

impl ServerConfig {
    /// The `listen` addresses as one line of text
    pub fn listen_display(&self) -> String {
        let addrs: Vec<String> = self.listen.iter().map(ListenAddr::to_string).collect();
        addrs.join(", ")
    }

    /// `unix_socket_mode` as permission bits, or `None` if it is not valid
    pub fn unix_socket_mode_bits(&self) -> Option<u32> {
        u32::from_str_radix(&self.unix_socket_mode, 8)
            .ok()
            .filter(|mode| *mode <= 0o777)
    }
}

/// Control API (`/api/v1/*`) configuration
///
/// The control API purges caches, queues crawls, registers sites and reports the
/// server configuration, and it answers on the same listener as customer sites.
/// It is therefore credentialed: callers present `Authorization: Bearer <token>`
/// and the token must appear in `tokens` (or `VELOSERVE_API_TOKEN`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApiConfig {
    /// Bearer tokens accepted by the control API
    ///
    /// The WHM plugin owns this list: creating or revoking a token in
    /// *WHM → VeloServe → Settings* rewrites this block and reloads the server.
    /// Standalone operators can set it by hand or use `VELOSERVE_API_TOKEN`.
    #[serde(default)]
    pub tokens: Vec<String>,
}

impl ApiConfig {
    /// Every token that authenticates a control-API request
    ///
    /// `VELOSERVE_API_TOKEN` is additive rather than an override: a cPanel box
    /// carries WHM-issued tokens in the config file, and the environment is how a
    /// standalone deployment supplies one without writing the secret to disk.
    /// Blank entries are dropped so an empty string can never be a credential.
    pub fn accepted_tokens(&self) -> impl Iterator<Item = &str> {
        API_TOKEN_ENV.as_deref().into_iter().chain(
            self.tokens
                .iter()
                .map(|token| token.trim())
                .filter(|token| !token.is_empty()),
        )
    }

    /// Whether any credential exists, i.e. whether the control API is usable
    pub fn is_enabled(&self) -> bool {
        self.accepted_tokens().next().is_some()
    }

    /// Tokens from the config file alone, ignoring the environment
    #[cfg(test)]
    fn configured_tokens(&self) -> Vec<&str> {
        self.tokens
            .iter()
            .map(|token| token.trim())
            .filter(|token| !token.is_empty())
            .collect()
    }
}

impl ServerConfig {
    /// `max_body_size` resolved to a byte count.
    ///
    /// `Config::validate` rejects an unparsable value at load time, so the
    /// fallback only applies to a `ServerConfig` assembled in code.
    pub fn max_body_size_bytes(&self) -> u64 {
        parse_byte_size(&self.max_body_size).unwrap_or(DEFAULT_MAX_BODY_SIZE_BYTES)
    }
}

const DEFAULT_MAX_BODY_SIZE_BYTES: u64 = 100 * 1024 * 1024;

/// Parse a size string such as `100M`, `512K`, `2G` or a plain byte count.
///
/// Returns `None` for anything unparsable, so a typo surfaces as a validation
/// error instead of quietly becoming some other limit.
fn parse_byte_size(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    // Accept both "100M" and "100MB".
    let trimmed = trimmed.strip_suffix(['b', 'B']).unwrap_or(trimmed);

    let (digits, multiplier) = match trimmed.as_bytes().last()? {
        b'k' | b'K' => (&trimmed[..trimmed.len() - 1], 1024),
        b'm' | b'M' => (&trimmed[..trimmed.len() - 1], 1024 * 1024),
        b'g' | b'G' => (&trimmed[..trimmed.len() - 1], 1024 * 1024 * 1024),
        _ => (trimmed, 1),
    };

    digits
        .trim_end()
        .parse::<u64>()
        .ok()?
        .checked_mul(multiplier)
}

fn default_listen() -> Vec<ListenAddr> {
    vec![ListenAddr::Tcp(([0, 0, 0, 0], 8080).into())]
}

/// Any local user may connect, as with a TCP listener on localhost.
fn default_unix_socket_mode() -> String {
    "0666".to_string()
}

fn default_workers() -> String {
    "auto".to_string()
}

fn default_max_connections() -> usize {
    10000
}

fn default_keepalive_timeout() -> u64 {
    75
}

fn default_request_timeout() -> u64 {
    60
}

fn default_max_body_size() -> String {
    "100M".to_string()
}

/// PHP configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhpConfig {
    /// PHP execution mode: "cgi", "socket" (vephp), or "embed"
    #[serde(default = "default_php_mode")]
    pub mode: PhpMode,

    /// Stack limit override for embed SAPI (e.g. "16M")
    #[serde(default = "default_embed_stack_limit")]
    pub embed_stack_limit: String,

    /// PHP version
    #[serde(default = "default_php_version")]
    pub version: String,

    /// Number of PHP worker processes
    #[serde(default = "default_php_workers")]
    pub workers: usize,

    /// PHP memory limit
    #[serde(default = "default_memory_limit")]
    pub memory_limit: String,

    /// Maximum execution time in seconds
    #[serde(default = "default_max_execution_time")]
    pub max_execution_time: u64,

    /// Path to PHP binary (auto-discovers EA-PHP if not set)
    #[serde(default)]
    pub binary_path: Option<String>,

    /// Unix socket path for vephp worker (used when mode = "socket")
    #[serde(default = "default_socket_path")]
    pub socket_path: String,

    /// Path to PHP error log file
    #[serde(default)]
    pub error_log: Option<String>,

    /// Display PHP errors in output (not recommended for production)
    #[serde(default)]
    pub display_errors: bool,

    /// Additional PHP configuration
    #[serde(default)]
    pub ini_settings: Vec<String>,

    /// Enable PHP
    #[serde(default = "default_true")]
    pub enable: bool,
}

impl Default for PhpConfig {
    fn default() -> Self {
        Self {
            mode: default_php_mode(),
            embed_stack_limit: default_embed_stack_limit(),
            version: default_php_version(),
            workers: default_php_workers(),
            memory_limit: default_memory_limit(),
            max_execution_time: default_max_execution_time(),
            binary_path: None,
            socket_path: default_socket_path(),
            error_log: None,
            display_errors: false,
            ini_settings: vec![],
            enable: true,
        }
    }
}

/// PHP execution mode
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PhpMode {
    /// Spawn php-cgi per request (simple, portable)
    Cgi,
    /// Connect to vephp persistent worker via Unix socket (like lsphp)
    Socket,
    /// Embedded PHP via libphp FFI (maximum performance, requires --features php-embed)
    Embed,
}

fn default_socket_path() -> String {
    "/run/veloserve/php.sock".to_string()
}

fn default_php_mode() -> PhpMode {
    PhpMode::Cgi
}

fn default_embed_stack_limit() -> String {
    "16M".to_string()
}

fn default_php_version() -> String {
    "8.2".to_string()
}

fn default_php_workers() -> usize {
    num_cpus::get() * 2
}

fn default_memory_limit() -> String {
    "256M".to_string()
}

fn default_max_execution_time() -> u64 {
    30
}

fn default_true() -> bool {
    true
}

/// Cache configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheConfig {
    /// Enable caching
    #[serde(default = "default_true")]
    pub enable: bool,

    /// Enable L1 in-memory cache layer.
    #[serde(default = "default_true")]
    pub l1_enabled: bool,

    /// Enable L2 persistent cache layer.
    #[serde(default = "default_true")]
    pub l2_enabled: bool,

    /// Cache storage backend
    #[serde(default = "default_cache_storage")]
    pub storage: CacheStorage,

    /// Memory limit for cache
    #[serde(default = "default_cache_memory_limit")]
    pub memory_limit: String,

    /// Default TTL in seconds
    #[serde(default = "default_cache_ttl")]
    pub default_ttl: u64,

    /// Redis URL (if using Redis backend)
    #[serde(default)]
    pub redis_url: Option<String>,

    /// Disk cache path
    #[serde(default = "default_cache_path")]
    pub disk_path: String,

    /// Enable cache warmer queue/worker.
    #[serde(default = "default_true")]
    pub warm_enabled: bool,

    /// Scheduled warm interval in seconds (0 disables scheduler).
    #[serde(default)]
    pub warm_schedule_secs: u64,

    /// Queue capacity for warm targets.
    #[serde(default = "default_warm_max_queue_size")]
    pub warm_max_queue_size: usize,

    /// Maximum concurrent warm workers.
    #[serde(default = "default_warm_max_concurrency")]
    pub warm_max_concurrency: usize,

    /// Per-target request timeout in milliseconds.
    #[serde(default = "default_warm_request_timeout_ms")]
    pub warm_request_timeout_ms: u64,

    /// Maximum retry attempts per target.
    #[serde(default = "default_warm_max_retries")]
    pub warm_max_retries: u8,

    /// Base retry backoff in milliseconds.
    #[serde(default = "default_warm_retry_backoff_ms")]
    pub warm_retry_backoff_ms: u64,

    /// Duplicate suppression window in seconds.
    #[serde(default = "default_warm_dedupe_window_secs")]
    pub warm_dedupe_window_secs: u64,

    /// Maximum deterministic targets queued per run.
    #[serde(default = "default_warm_batch_size")]
    pub warm_batch_size: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enable: true,
            l1_enabled: true,
            l2_enabled: true,
            storage: CacheStorage::Memory,
            memory_limit: default_cache_memory_limit(),
            default_ttl: default_cache_ttl(),
            redis_url: None,
            disk_path: default_cache_path(),
            warm_enabled: true,
            warm_schedule_secs: 0,
            warm_max_queue_size: default_warm_max_queue_size(),
            warm_max_concurrency: default_warm_max_concurrency(),
            warm_request_timeout_ms: default_warm_request_timeout_ms(),
            warm_max_retries: default_warm_max_retries(),
            warm_retry_backoff_ms: default_warm_retry_backoff_ms(),
            warm_dedupe_window_secs: default_warm_dedupe_window_secs(),
            warm_batch_size: default_warm_batch_size(),
        }
    }
}

fn default_cache_storage() -> CacheStorage {
    CacheStorage::Memory
}

fn default_cache_memory_limit() -> String {
    "512M".to_string()
}

fn default_cache_ttl() -> u64 {
    3600
}

fn default_cache_path() -> String {
    "/var/cache/veloserve".to_string()
}

fn default_warm_max_queue_size() -> usize {
    2048
}

fn default_warm_max_concurrency() -> usize {
    4
}

fn default_warm_request_timeout_ms() -> u64 {
    5000
}

fn default_warm_max_retries() -> u8 {
    2
}

fn default_warm_retry_backoff_ms() -> u64 {
    250
}

fn default_warm_dedupe_window_secs() -> u64 {
    120
}

fn default_warm_batch_size() -> usize {
    64
}

/// Cache storage backend
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CacheStorage {
    Memory,
    Disk,
    Redis,
}

/// SSL/TLS configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SslConfig {
    /// Path to certificate file
    pub cert: String,

    /// Path to private key file
    pub key: String,

    /// Enabled protocols
    #[serde(default = "default_protocols")]
    pub protocols: Vec<String>,

    /// Enable OCSP stapling
    #[serde(default)]
    pub ocsp_stapling: bool,
}

fn default_protocols() -> Vec<String> {
    vec!["TLSv1.2".to_string(), "TLSv1.3".to_string()]
}

/// A TLS protocol version VeloServe can serve.
///
/// Kept free of `rustls` types so the config module stays independent of the
/// TLS backend; `server::tls` maps these onto rustls' version constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsVersion {
    Tls12,
    Tls13,
}

impl SslConfig {
    /// Parse `protocols` into the versions to enable, in config order.
    ///
    /// `Err` carries a message suitable for a validation error. Duplicates are
    /// collapsed rather than rejected — repeating a version is harmless and
    /// says the same thing as listing it once.
    pub fn protocol_versions(&self) -> Result<Vec<TlsVersion>, String> {
        if self.protocols.is_empty() {
            return Err(
                "ssl.protocols must list at least one protocol (\"TLSv1.2\", \"TLSv1.3\")"
                    .to_string(),
            );
        }

        let mut versions: Vec<TlsVersion> = Vec::with_capacity(self.protocols.len());
        for raw in &self.protocols {
            let version = parse_tls_version(raw).ok_or_else(|| {
                format!(
                    "ssl.protocols contains \"{}\"; VeloServe serves only \"TLSv1.2\" and \
                     \"TLSv1.3\" (TLS 1.0/1.1 and SSLv2/v3 are not supported)",
                    raw
                )
            })?;
            if !versions.contains(&version) {
                versions.push(version);
            }
        }

        Ok(versions)
    }
}

/// Map a configured protocol name onto a version, or `None` if unsupported.
///
/// Both the `TLSv1.2` spelling used throughout the docs and the shorter
/// `TLS1.2` are accepted, case-insensitively. Anything else — including the
/// legacy versions rustls cannot speak — is rejected by the caller rather than
/// skipped, so a typo cannot quietly widen what the server accepts.
fn parse_tls_version(raw: &str) -> Option<TlsVersion> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tlsv1.2" | "tls1.2" => Some(TlsVersion::Tls12),
        "tlsv1.3" | "tls1.3" => Some(TlsVersion::Tls13),
        _ => None,
    }
}

/// Virtual host configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualHostConfig {
    /// Domain name
    pub domain: String,

    /// Document root
    pub root: String,

    /// Platform type (wordpress, magento2, custom)
    #[serde(default)]
    pub platform: Option<String>,

    /// Per-vhost SSL certificate path (enables SNI for this domain)
    #[serde(default)]
    pub ssl_certificate: Option<String>,

    /// Per-vhost SSL key path
    #[serde(default)]
    pub ssl_certificate_key: Option<String>,

    /// Virtual host specific cache settings
    #[serde(default)]
    pub cache: Option<VHostCacheConfig>,

    /// Index files
    #[serde(default = "default_index_files")]
    pub index: Vec<String>,

    /// Error pages, keyed by HTTP status code: `{ 404 = "/404.html" }`
    #[serde(default, deserialize_with = "deserialize_error_pages")]
    pub error_pages: std::collections::HashMap<u16, String>,
}

/// Deserialize `error_pages` from TOML.
///
/// TOML table keys are always strings, so `404 = "/404.html"` arrives as the
/// string `"404"` and cannot map straight onto `u16`. Parse it here and reject
/// anything that is not a status code, rather than silently dropping the entry.
fn deserialize_error_pages<'de, D>(
    deserializer: D,
) -> Result<std::collections::HashMap<u16, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;

    let raw = std::collections::HashMap::<String, String>::deserialize(deserializer)?;
    let mut pages = std::collections::HashMap::with_capacity(raw.len());

    for (status, page) in raw {
        let code: u16 = status.parse().map_err(|_| {
            D::Error::custom(format!("error_pages key '{}' is not a number", status))
        })?;

        if !(400..=599).contains(&code) {
            return Err(D::Error::custom(format!(
                "error_pages key '{}' is not a 4xx or 5xx status code",
                status
            )));
        }

        pages.insert(code, page);
    }

    Ok(pages)
}

fn default_index_files() -> Vec<String> {
    vec!["index.php".to_string(), "index.html".to_string()]
}

/// Virtual host cache configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VHostCacheConfig {
    /// Enable caching for this vhost
    #[serde(default = "default_true")]
    pub enable: bool,

    /// Cache TTL in seconds
    #[serde(default = "default_cache_ttl")]
    pub ttl: u64,

    /// Vary headers
    #[serde(default)]
    pub vary: Vec<String>,

    /// Excluded paths from caching
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.server.listen_display(), "0.0.0.0:8080");
        assert!(config.cache.enable);
        assert!(config.cache.l1_enabled);
        assert!(config.cache.l2_enabled);
        assert!(config.php.enable);
    }

    #[test]
    fn test_api_tokens_default_to_empty() {
        // The control API is off until an operator opts in.
        assert!(ApiConfig::default().configured_tokens().is_empty());
    }

    #[test]
    fn test_configured_tokens_are_trimmed() {
        let config = ApiConfig {
            tokens: vec!["  padded-token  ".to_string()],
        };
        assert_eq!(config.configured_tokens(), vec!["padded-token"]);
    }

    #[test]
    fn test_blank_tokens_are_dropped() {
        // A blank entry must not become a credential a caller can present.
        let config = ApiConfig {
            tokens: vec![
                "".to_string(),
                "   ".to_string(),
                "\t\n".to_string(),
                "real-token".to_string(),
            ],
        };
        assert_eq!(config.configured_tokens(), vec!["real-token"]);
    }

    #[test]
    fn test_api_tokens_parse_from_the_block_the_whm_plugin_writes() {
        // Shape produced by cpanel/whm/veloserve.cgi `sync_tokens_to_config`.
        let toml = r#"
            [server]
            listen = "127.0.0.1:9000"

            [api]
            tokens = [
              "aaaabbbbccccddddeeeeffff00001111",
              "1111000fffeeeeddddccccbbbbaaaa22",
            ]
        "#;
        let config: Config = toml::from_str(toml).expect("parse config");
        assert_eq!(
            config.api.configured_tokens(),
            vec![
                "aaaabbbbccccddddeeeeffff00001111",
                "1111000fffeeeeddddccccbbbbaaaa22"
            ]
        );
    }

    #[test]
    fn test_config_without_api_block_still_parses() {
        // Existing installs have no [api] section; they must load and simply
        // leave the control API disabled.
        let toml = r#"
            [server]
            listen = "127.0.0.1:9000"
        "#;
        let config: Config = toml::from_str(toml).expect("parse config");
        assert!(config.api.configured_tokens().is_empty());
    }

    #[test]
    fn test_parse_config() {
        let toml = r#"
            [server]
            listen = "127.0.0.1:9000"
            workers = "4"
            max_connections = 5000

            [php]
            version = "8.3"
            workers = 8

            [cache]
            enable = true
            storage = "memory"
            default_ttl = 7200
        "#;

        let config = Config::from_toml(toml).unwrap();
        assert_eq!(config.server.listen_display(), "127.0.0.1:9000");
        assert_eq!(config.server.workers, "4");
        assert_eq!(config.php.version, "8.3");
        assert_eq!(config.cache.default_ttl, 7200);
    }

    #[test]
    fn test_listen_accepts_one_address_or_a_list() {
        let listen = |value: &str| {
            Config::from_toml(&format!("[server]\nlisten = {value}"))
                .map(|config| config.server.listen_display())
                .map_err(|e| e.to_string())
        };

        #[cfg(unix)]
        {
            assert_eq!(listen(r#""unix:/run/v.sock""#).unwrap(), "unix:/run/v.sock");
            assert_eq!(
                listen(r#"["127.0.0.1:80", "unix:/run/v.sock"]"#).unwrap(),
                "127.0.0.1:80, unix:/run/v.sock"
            );
            assert!(listen(r#""unix:v.sock""#)
                .unwrap_err()
                .contains("absolute path"));
        }
        assert!(listen(r#""localhost""#).unwrap_err().contains("IP:port"));
        assert!(listen("[]").is_err());
    }

    #[test]
    fn test_unix_socket_mode_must_be_octal_permissions() {
        for (mode, valid) in [
            ("0660", true),
            ("600", true),
            ("0888", false),
            ("7777", false),
            ("rw", false),
        ] {
            let toml = format!("[server]\nunix_socket_mode = \"{mode}\"");
            assert_eq!(Config::from_toml(&toml).is_ok(), valid, "{mode}");
        }
    }

    #[test]
    fn test_parse_byte_size() {
        assert_eq!(parse_byte_size("100M"), Some(100 * 1024 * 1024));
        assert_eq!(parse_byte_size("100MB"), Some(100 * 1024 * 1024));
        assert_eq!(parse_byte_size(" 512k "), Some(512 * 1024));
        assert_eq!(parse_byte_size("2G"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_byte_size("1048576"), Some(1_048_576));
        assert_eq!(parse_byte_size("0"), Some(0));

        assert_eq!(parse_byte_size(""), None);
        assert_eq!(parse_byte_size("M"), None);
        assert_eq!(parse_byte_size("100 megabytes"), None);
        assert_eq!(parse_byte_size("-1"), None);
        // Would overflow u64 rather than wrap to a small limit.
        assert_eq!(parse_byte_size("18446744073709551615G"), None);
    }

    #[test]
    fn test_max_body_size_bytes() {
        let config = Config::default();
        assert_eq!(config.server.max_body_size_bytes(), 100 * 1024 * 1024);
    }

    #[test]
    fn test_rejects_unparsable_max_body_size() {
        let toml = r#"
            [server]
            max_body_size = "100 megabytes"
        "#;

        let err = Config::from_toml(toml).expect_err("unparsable max_body_size must be rejected");
        assert!(
            err.to_string().contains("max_body_size"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_rejects_zero_max_body_size() {
        let toml = r#"
            [server]
            max_body_size = "0"
        "#;

        assert!(Config::from_toml(toml).is_err());
    }

    #[test]
    fn test_worker_threads() {
        let mut config = Config::default();
        config.server.workers = "4".to_string();
        assert_eq!(config.worker_threads(), 4);

        config.server.workers = "auto".to_string();
        assert!(config.worker_threads() > 0);
    }

    fn ssl_config_with(protocols: &[&str]) -> SslConfig {
        SslConfig {
            cert: "/etc/veloserve/ssl/cert.pem".to_string(),
            key: "/etc/veloserve/ssl/key.pem".to_string(),
            protocols: protocols.iter().map(|p| p.to_string()).collect(),
            ocsp_stapling: false,
        }
    }

    #[test]
    fn test_default_protocols_parse_to_both_versions() {
        let ssl = SslConfig {
            protocols: default_protocols(),
            ..ssl_config_with(&[])
        };
        assert_eq!(
            ssl.protocol_versions().unwrap(),
            vec![TlsVersion::Tls12, TlsVersion::Tls13]
        );
    }

    #[test]
    fn test_protocol_versions_are_order_preserving_and_deduped() {
        let ssl = ssl_config_with(&["TLSv1.3", "TLSv1.2", "tls1.3"]);
        assert_eq!(
            ssl.protocol_versions().unwrap(),
            vec![TlsVersion::Tls13, TlsVersion::Tls12]
        );
    }

    #[test]
    fn test_protocol_version_spellings() {
        assert_eq!(parse_tls_version("TLSv1.2"), Some(TlsVersion::Tls12));
        assert_eq!(parse_tls_version("tlsv1.2"), Some(TlsVersion::Tls12));
        assert_eq!(parse_tls_version("TLS1.2"), Some(TlsVersion::Tls12));
        assert_eq!(parse_tls_version(" TLSv1.3 "), Some(TlsVersion::Tls13));

        // Legacy versions rustls cannot speak must not be silently dropped.
        assert_eq!(parse_tls_version("TLSv1.1"), None);
        assert_eq!(parse_tls_version("TLSv1.0"), None);
        assert_eq!(parse_tls_version("SSLv3"), None);
        assert_eq!(parse_tls_version("TLSv1.4"), None);
        assert_eq!(parse_tls_version(""), None);
    }

    #[test]
    fn test_rejects_unsupported_protocol() {
        let toml = r#"
            [ssl]
            cert = "/etc/veloserve/ssl/cert.pem"
            key = "/etc/veloserve/ssl/key.pem"
            protocols = ["TLSv1.1", "TLSv1.2"]
        "#;

        let err = Config::from_toml(toml).expect_err("TLSv1.1 must be rejected, not ignored");
        assert!(
            err.to_string().contains("TLSv1.1"),
            "error should name the offending value: {}",
            err
        );
    }

    #[test]
    fn test_rejects_empty_protocol_list() {
        let toml = r#"
            [ssl]
            cert = "/etc/veloserve/ssl/cert.pem"
            key = "/etc/veloserve/ssl/key.pem"
            protocols = []
        "#;

        assert!(Config::from_toml(toml).is_err());
    }

    #[test]
    fn test_accepts_single_protocol() {
        let toml = r#"
            [ssl]
            cert = "/etc/veloserve/ssl/cert.pem"
            key = "/etc/veloserve/ssl/key.pem"
            protocols = ["TLSv1.3"]
        "#;

        let config = Config::from_toml(toml).expect("TLSv1.3-only is a valid configuration");
        let ssl = config.ssl.expect("[ssl] section parsed");
        assert_eq!(ssl.protocol_versions().unwrap(), vec![TlsVersion::Tls13]);
    }

    #[test]
    fn test_omitted_protocols_defaults_to_both() {
        let toml = r#"
            [ssl]
            cert = "/etc/veloserve/ssl/cert.pem"
            key = "/etc/veloserve/ssl/key.pem"
        "#;

        let config = Config::from_toml(toml).expect("protocols is optional");
        let ssl = config.ssl.expect("[ssl] section parsed");
        assert_eq!(
            ssl.protocol_versions().unwrap(),
            vec![TlsVersion::Tls12, TlsVersion::Tls13]
        );
    }

    #[test]
    fn test_parse_error_pages() {
        let toml = r#"
            [[virtualhost]]
            domain = "example.com"
            root = "/var/www/html"
            error_pages = { 404 = "/404.html", 500 = "/500.html" }
        "#;

        let config = Config::from_toml(toml).unwrap();
        let vhost = &config.virtualhost[0];
        assert_eq!(
            vhost.error_pages.get(&404).map(String::as_str),
            Some("/404.html")
        );
        assert_eq!(
            vhost.error_pages.get(&500).map(String::as_str),
            Some("/500.html")
        );
    }

    #[test]
    fn test_error_pages_default_to_empty() {
        let toml = r#"
            [[virtualhost]]
            domain = "example.com"
            root = "/var/www/html"
        "#;

        let config = Config::from_toml(toml).unwrap();
        assert!(config.virtualhost[0].error_pages.is_empty());
    }

    #[test]
    fn test_error_pages_reject_invalid_status_codes() {
        for key in ["notanumber", "200", "999"] {
            let toml = format!(
                r#"
                [[virtualhost]]
                domain = "example.com"
                root = "/var/www/html"
                error_pages = {{ {} = "/page.html" }}
                "#,
                key
            );

            assert!(
                Config::from_toml(&toml).is_err(),
                "error_pages key '{}' should be rejected",
                key
            );
        }
    }
}

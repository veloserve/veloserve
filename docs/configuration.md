# Configuration Reference

VeloServe uses TOML configuration files. Default location: `/etc/veloserve/veloserve.toml`

## Full Configuration Example

```toml
# =============================================================================
# VeloServe Configuration
# Documentation: https://veloserve.io/docs/configuration
# =============================================================================

# -----------------------------------------------------------------------------
# Server Settings
# -----------------------------------------------------------------------------
[server]
# IP and port to listen on (required)
# Also accepts a Unix domain socket, or a list to use several at once:
#   listen = "unix:/run/veloserve/http.sock"
#   listen = ["127.0.0.1:8080", "unix:/run/veloserve/http.sock"]
listen = "0.0.0.0:8080"

# Permissions of Unix sockets in `listen`, in octal. The default lets every
# local user connect, as they can to a TCP port on localhost. With "0660", only
# the user and group VeloServe runs as can connect.
# unix_socket_mode = "0666"

# HTTPS listener (optional, requires TLS config)
# listen_ssl = "0.0.0.0:443"

# Number of worker threads
# Options: "auto" (uses CPU cores), or specific number like "4"
workers = "auto"

# Maximum concurrent connections, across all listeners combined.
# At the limit the server stops accepting, leaving new connections in the
# kernel backlog until a slot frees up. Each listener reserves one slot while
# waiting for a connection, so keep this comfortably above the listener count.
max_connections = 10000

# How long a connection may hold a slot without a request in flight, in
# seconds. Covers the TLS handshake, reading each request head, and the idle
# wait between keep-alive requests; a connection that exceeds it is closed.
# Set to 0 to disable (not recommended — it is what bounds slowloris).
keepalive_timeout = 75

# How long one request may take to produce a response, in seconds. Covers
# reading the request body, cache lookups, filesystem work and PHP execution;
# a request that exceeds it is answered with 504 Gateway Timeout.
# Set to 0 to disable (not recommended — it is what bounds a stalled upload).
request_timeout = 60

# Request body size limit (e.g., "10M", "100K", "1G")
# A request whose body exceeds this is answered with 413 Payload Too Large.
max_body_size = "100M"

# -----------------------------------------------------------------------------
# Control API Settings
# -----------------------------------------------------------------------------
# The /api/v1/* control API answers on the listener above and can purge every
# site's cache, so it refuses all requests until at least one bearer token is
# configured. On cPanel the WHM plugin writes and reloads this block when an
# operator creates or revokes a token; VELOSERVE_API_TOKEN adds one more without
# writing the secret to disk.
# [api]
# tokens = ["a-generated-secret"]

# -----------------------------------------------------------------------------
# TLS/HTTPS Settings
# -----------------------------------------------------------------------------
# HTTPS is enabled by setting [server] listen_ssl together with a usable
# certificate — either the [ssl] section below, or per-virtualhost
# ssl_certificate / ssl_certificate_key.
# [ssl]
# # Certificate file path
# cert = "/etc/veloserve/ssl/cert.pem"
#
# # Private key file path
# key = "/etc/veloserve/ssl/key.pem"
#
# # TLS versions to serve. Accepted values are "TLSv1.2" and "TLSv1.3"; TLS 1.0,
# # TLS 1.1 and SSLv2/v3 are not supported and are rejected at startup rather
# # than ignored. Listing only "TLSv1.3" turns TLS 1.2 off.
# protocols = ["TLSv1.2", "TLSv1.3"]
#
# # Staple OCSP responses (parsed, not yet implemented)
# ocsp_stapling = false

# -----------------------------------------------------------------------------
# PHP Settings
# -----------------------------------------------------------------------------
[php]
# Enable PHP processing
enable = true

# PHP execution mode: "cgi", "socket" or "embed"
# "socket" - Uses the vephp worker on socket_path
# "cgi" - Uses php-cgi binary (default, works everywhere)
# "embed" - Uses embedded PHP SAPI (requires --features php-embed)
mode = "cgi"

# PHP version (for display/logging)
version = "8.3"

# Path to PHP binary
# CGI mode: use php-cgi
# SAPI mode: uses embedded libphp (when compiled with --features php-embed)
binary_path = "/usr/bin/php-cgi"

# PHP requests handled at the same time ("embed" handles one at a time)
workers = 4

# PHP memory limit per request
memory_limit = "256M"

# Maximum script execution time in seconds
max_execution_time = 30

# Stack limit for embed SAPI (e.g., "16M", "512M")
# Increase this if you encounter stack overflow errors with complex PHP scripts
embed_stack_limit = "512M"

# -----------------------------------------------------------------------------
# PHP Error Logging
# -----------------------------------------------------------------------------
# Path to PHP error log file
# All PHP errors, warnings, and notices will be logged here
# error_log = "/var/log/veloserve/php_errors.log"

# Display PHP errors in browser output
# WARNING: Set to false in production to avoid exposing sensitive information
display_errors = false

# Custom php.ini settings (passed as -d arguments)
# Note: error_log and display_errors are configured above, don't duplicate them here
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=128",
    "opcache.max_accelerated_files=10000",
    "upload_max_filesize=64M",
    "post_max_size=64M"
]

# -----------------------------------------------------------------------------
# Cache Settings
# -----------------------------------------------------------------------------
[cache]
# Enable caching
enable = true

# Enable L1 in-process memory cache
l1_enabled = true

# Enable L2 persistent cache layer
l2_enabled = true

# Cache storage backend: "memory", "disk", or "redis"
storage = "memory"

# Memory cache size limit (for memory backend)
memory_limit = "256M"

# Disk cache directory (for disk backend)
# disk_path = "/var/cache/veloserve"

# Redis connection (for redis backend)
# redis_url = "redis://localhost:6379"
# Redis keys are namespaced as:
# veloserve:v1:entry:page:<host>:<path>:site:<site>:store:<store>:variant:<variant>

# Default TTL in seconds
default_ttl = 3600

# Cache warming queue
warm_enabled = true

# Scheduled deterministic warming interval in seconds (0 disables scheduler)
warm_schedule_secs = 0

# Queue capacity and worker concurrency
warm_max_queue_size = 2048
warm_max_concurrency = 4

# Request timeout + resilience for warm jobs
warm_request_timeout_ms = 5000
warm_max_retries = 2
warm_retry_backoff_ms = 250
warm_dedupe_window_secs = 120
warm_batch_size = 64

# -----------------------------------------------------------------------------
# Virtual Host Configuration
# -----------------------------------------------------------------------------
[[virtualhost]]
# Domain name (* for catch-all). One entry per name: www.example.com needs its own.
domain = "*"

# Document root (required)
root = "/var/www/html"

# Index files (in order of priority)
index = ["index.php", "index.html", "index.htm"]

# "wordpress" or "magento2": which usual pages cache warming visits
# platform = "wordpress"

# Custom error pages, keyed by status code (4xx and 5xx only). Each value is a
# path under this virtual host's document root. Only errors VeloServe generates
# itself are replaced — a 404 or 500 produced by a PHP application keeps that
# application's own response. PHP error pages are not supported, and a page that
# is missing, is not a regular file or is larger than 1 MiB falls back to the
# built-in body.
# error_pages = { 404 = "/404.html", 500 = "/500.html" }

# Per-vhost cache settings
[virtualhost.cache]
enable = true
ttl = 3600

# URLs to exclude from caching
exclude = [
    "/wp-admin/*",
    "/wp-login.php",
    "/admin/*",
    "/checkout/*",
    "/cart/*",
    "/my-account/*"
]

# Cache a separate entry per value of these request headers.
# Values are compared case-insensitively and order-insensitively, so
# "gzip, deflate" and "deflate,gzip" share one entry. A request that omits a
# listed header is its own variant.
# vary = ["Accept-Encoding", "Accept-Language"]
```

Settings that VeloServe does not know are ignored without a message. The log goes to
standard output; there are no settings for access logs, rewrite rules, response
headers or rate limits.

## Minimal Configuration

```toml
[server]
listen = "0.0.0.0:8080"

[php]
enable = true

[[virtualhost]]
domain = "*"
root = "/var/www/html"
```

## Multiple Virtual Hosts

```toml
[server]
listen = "0.0.0.0:80"

[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
platform = "wordpress"

[[virtualhost]]
domain = "www.example.com"
root = "/var/www/example.com"
platform = "wordpress"

[[virtualhost]]
domain = "shop.example.com"
root = "/var/www/magento"
platform = "magento2"

[[virtualhost]]
domain = "*"
root = "/var/www/default"
```

## See Also

- [Environment Variables](environment-variables.md)
- [PHP Configuration](php.md)
- [Caching Guide](caching.md)

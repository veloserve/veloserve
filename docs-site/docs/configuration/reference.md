# Configuration Reference

VeloServe uses TOML configuration files. The default location is `/etc/veloserve/veloserve.toml`.

## Full Configuration Example

```toml
# Server Settings
[server]
listen = "0.0.0.0:8080"
listen_ssl = "0.0.0.0:443"
workers = "auto"
max_connections = 10000
keepalive_timeout = 75
request_timeout = 60
max_body_size = "100M"

# PHP
[php]
enable = true
mode = "cgi"
version = "8.3"
binary_path = "/usr/bin/php-cgi"
workers = 4
memory_limit = "256M"
max_execution_time = 30
embed_stack_limit = "512M"
error_log = "/var/log/veloserve/php_errors.log"
display_errors = false
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=128",
]

# Cache
[cache]
enable = true
storage = "memory"
memory_limit = "256M"
default_ttl = 3600

# SSL (global fallback)
[ssl]
cert = "/etc/veloserve/ssl/cert.pem"
key = "/etc/veloserve/ssl/key.pem"

# Virtual Hosts
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
index = ["index.php", "index.html"]
platform = "wordpress"
ssl_certificate = "/path/to/cert.pem"
ssl_certificate_key = "/path/to/key.pem"

[virtualhost.cache]
enable = true
ttl = 3600
exclude = ["/wp-admin/*", "/wp-login.php"]

```

Settings that VeloServe does not know are ignored without a message, so check
the spelling if one has no effect.

## Not in effect in 1.0.7

| Setting | In 1.0.7 |
|---------|----------|
| `max_connections`, `keepalive_timeout`, `request_timeout`, `max_body_size` | Accepted, but no limit is applied. Set limits in a proxy in front of VeloServe |
| `[ssl] protocols` | Ignored: TLS 1.2 and 1.3 are always on |
| `[virtualhost.cache] vary` | Ignored: every visitor gets the same cached page |
| `[[virtualhost]] error_pages` | Do not use it: the server does not start |
| `listen` with a Unix socket or a list | Not supported: one `IP:port` only |

All of them work from 1.1.0.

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

## Section Reference

Each configuration section is documented in detail:

- **[Virtual Hosts](virtual-hosts.md)** — domain routing, document roots, per-vhost settings
- **[PHP](php.md)** — CGI/SAPI mode, workers, INI settings
- **[Cache](cache.md)** — caching backends, TTL, exclusions
- **[SSL/TLS](ssl-tls.md)** — certificates and TLS versions
- **[Security](security.md)** — what is protected by default, and what is not
- **[Logging](logging.md)** — where the log goes and how to change its level

## Config File Location

| Context | Default Path |
|---------|-------------|
| Standalone | `/etc/veloserve/veloserve.toml` |
| cPanel | `/etc/veloserve/veloserve.toml` |
| Custom | Pass `--config /path/to/file.toml` |

## Testing Configuration

```bash
veloserve --config /etc/veloserve/veloserve.toml config test
```

It finds errors in the file, but not a wrong `listen` address or a missing
certificate. Check the log after a restart.

## Applying Changes

Restart the server. Open connections are closed.

```bash
systemctl restart veloserve
```

!!! warning "Do not send SIGHUP"
    In 1.0.7 it stops the server. From 1.1.0, `SIGHUP`, `systemctl reload` and
    `veloserve config reload` apply changes without dropping connections.

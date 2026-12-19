# Cache Configuration

VeloServe includes a built-in multi-layer cache system. This page focuses on the current page-cache runtime behavior and cache management interfaces.

## Configuration

```toml
[cache]
enable = true
l1_enabled = true
l2_enabled = true
storage = "memory"
memory_limit = "256M"
default_ttl = 3600
disk_path = "/var/cache/veloserve"
warm_enabled = true
warm_schedule_secs = 0
warm_max_queue_size = 2048
warm_max_concurrency = 4
warm_request_timeout_ms = 5000
warm_max_retries = 2
warm_retry_backoff_ms = 250
warm_dedupe_window_secs = 120
warm_batch_size = 64
```

## Options Reference

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `enable` | bool | `true` | Enable caching |
| `l1_enabled` | bool | `true` | Enable L1 in-process memory cache |
| `l2_enabled` | bool | `true` | Enable L2 persistent cache layer |
| `storage` | string | `"memory"` | Backend: `"memory"`, `"disk"`, or `"redis"` |
| `memory_limit` | string | `"256M"` | Max memory for cache (memory backend) |
| `disk_path` | string | none | Directory for disk cache |
| `redis_url` | string | none | Redis connection URL |
| `default_ttl` | int | `3600` | Default TTL in seconds |
| `warm_enabled` | bool | `true` | Enable warm queue + workers |
| `warm_schedule_secs` | int | `0` | Deterministic scheduled warm interval (seconds) |
| `warm_max_queue_size` | int | `2048` | Warm target queue capacity |
| `warm_max_concurrency` | int | `4` | Concurrent warm workers |
| `warm_request_timeout_ms` | int | `5000` | Timeout per warm request |
| `warm_max_retries` | int | `2` | Retry attempts per failed target |
| `warm_retry_backoff_ms` | int | `250` | Base exponential backoff |
| `warm_dedupe_window_secs` | int | `120` | Duplicate target suppression window |
| `warm_batch_size` | int | `64` | Max deterministic targets per run |

## Storage Backends

### Layer Model

VeloServe uses a read-through/write-through flow:

- L1: in-process memory cache (fast path)
- L2: persistent cache, on disk or in Redis

On read: L1 miss falls back to L2, and L2 hits are promoted to L1.  
On write: entries are written to both enabled layers.

### Memory

Fastest option. Cached data lives in VeloServe's process memory:

```toml
[cache]
storage = "memory"
memory_limit = "1G"
```

### Disk

Persistent across restarts. Good for large caches:

```toml
[cache]
storage = "disk"
disk_path = "/var/cache/veloserve"
```

### Redis

Shared cache across multiple VeloServe instances:

```toml
[cache]
storage = "redis"
redis_url = "redis://localhost:6379"
```

## Per-Vhost Cache Rules

```toml
[virtualhost.cache]
enable = true
ttl = 3600
exclude = [
    "/wp-admin/*",
    "/wp-login.php",
    "/admin/*",
    "/checkout/*",
    "/cart/*",
    "/my-account/*"
]
```

When `virtualhost.cache.enable = false`, page cache is disabled for that vhost.  
The `exclude` list supports exact matches and prefix rules with `*`.

## Runtime Behavior

- Caches only `GET/HEAD` responses with `200` status and `text/html` content type
- Skips requests with query strings
- Skips requests with auth/session cookies (WordPress/PHP session style cookies)
- Skips responses with `Set-Cookie`, `Cache-Control: private`, or `Cache-Control: no-store`
- Adds `X-Cache: HIT` or `X-Cache: MISS` response headers
- One copy per host and path, for HTTP and HTTPS alike. `[virtualhost.cache] vary`
  is ignored in 1.0.7, so turn the cache off for sites that send different pages for
  the same address, for example by language or device
- A cached page keeps only its `Content-Type`. Other headers the application set are
  missing on a hit. From 1.1.0 they are kept

## When files change

From 1.1.0, VeloServe makes a page again as soon as its own file changed, for
example `index.html`, or `contact.php` for `/contact.php`. It does not matter
whether you changed it in VeloPanel, over SFTP or with `git pull`. A deleted file,
or a new `index.php` next to `index.html`, also counts.

VeloServe cannot see which other files a PHP script includes, or what it reads from
a database. Purge the site after changing those, for example a WordPress theme file.

In 1.0.7, a page stays in the cache until its TTL ends, whatever changed. Purge the
site after every change.

## Cache Management API

Every route below requires `Authorization: Bearer <token>`, where the token comes
from `[api] tokens` in `veloserve.toml` or the `VELOSERVE_API_TOKEN`
environment variable. The control API shares the public listener with your sites,
so it stays refused (`503`) until a token is configured; requests with a missing
or wrong token get `401`.

```bash
# Server status
GET /api/v1/status

# Cache config and stats (useful for cPanel/WHM integrations)
GET /api/v1/cache/config
GET /api/v1/cache/stats

# Purge all entries
POST /api/v1/cache/purge

# Purge by domain tag
POST /api/v1/cache/purge?domain=example.com

# Purge one page key (domain + path)
POST /api/v1/cache/purge?domain=example.com&path=/shop

# Purge by custom tag
POST /api/v1/cache/purge?tag=category_5

# Warmup request list
POST /api/v1/cache/warm?url=/&url=/shop&url=/blog

# Warm with JSON payload
POST /api/v1/cache/warm
# { "urls": ["/", "/shop"], "domain": "example.com", "trigger": "manual" }
```

!!! warning "Check the parameters of a purge"
    In 1.0.7 a purge with a misspelled parameter, or with a path but no domain,
    empties the whole cache. From 1.1.0 it is refused with `400`.

## Cache Management CLI

```bash
veloserve cache warm --url https://example.com/
veloserve cache warm --urls warm-targets.txt --api http://127.0.0.1:8080
veloserve cache warm --deterministic --api http://127.0.0.1:8080
```

In 1.0.7, `veloserve cache purge` and `cache stats` do not reach the server. Use the
API above. They work from 1.1.0.

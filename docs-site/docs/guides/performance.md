# Performance Tuning

Settings that affect how fast VeloServe answers. Measure your own site before and
after a change: the result depends mostly on the application.

## Quick Wins

1. **Enable the built-in cache** — repeated requests do not start PHP at all
2. **Set enough PHP workers** — requests wait when all are busy
3. **Try SAPI mode** — no new PHP process per request, but only one PHP request at a time

## Server Tuning

```toml
[server]
workers = "auto"           # Uses all CPU cores
max_connections = 10000    # Increase for high-traffic sites
keepalive_timeout = 75     # Keep connections alive
request_timeout = 60       # Prevent slow clients from blocking
```

### Worker Count

- **`"auto"`** — uses the number of CPU cores (recommended)
- Set a specific number if you want to reserve cores for other processes

## PHP Tuning

### CGI Mode

```toml
[php]
workers = 16              # PHP requests handled at the same time
memory_limit = "256M"
max_execution_time = 30
```

### SAPI Mode

```toml
[php]
mode = "embed"
embed_stack_limit = "512M"
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=256",
    "opcache.max_accelerated_files=20000",
    "opcache.validate_timestamps=0",
    "opcache.interned_strings_buffer=16",
    "opcache.fast_shutdown=1",
    "output_buffering=4096",
    "realpath_cache_size=4096K",
    "realpath_cache_ttl=600"
]
```

OPcache keeps compiled scripts in the memory of the PHP process. In CGI mode that
process ends with each request, so OPcache has little effect there.

## Cache Tuning

```toml
[cache]
enable = true
storage = "memory"
memory_limit = "1G"      # Larger = more pages cached
default_ttl = 3600
```

### Cache Hit Rate

Monitor your cache performance:

```bash
veloserve cache stats
```

Aim for a hit rate above 90%. If lower:

- Increase `memory_limit`
- Review cache exclusion rules
- Increase TTL where appropriate

## Operating System Tuning

### File Descriptors

Increase the file descriptor limit for high-concurrency:

```bash
# /etc/security/limits.conf
* soft nofile 65536
* hard nofile 65536
```

Or in the systemd service:

```ini
[Service]
LimitNOFILE=65536
```

### TCP Tuning

```bash
# /etc/sysctl.conf
net.core.somaxconn = 65535
net.ipv4.tcp_max_syn_backlog = 65535
net.ipv4.tcp_tw_reuse = 1
net.core.netdev_max_backlog = 65535
```

Apply with:

```bash
sudo sysctl -p
```

## Benchmarking

Use `wrk` or `hey` to benchmark:

```bash
# Install wrk
sudo apt install wrk

# Benchmark static file
wrk -t4 -c100 -d30s http://localhost:8080/

# Benchmark PHP
wrk -t4 -c100 -d30s http://localhost:8080/index.php

# Using hey (Go-based)
hey -n 10000 -c 100 http://localhost:8080/
```

VeloServe has no published benchmarks yet.

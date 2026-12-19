# CLI Commands

VeloServe command-line interface reference.

## Basic Usage

```bash
veloserve [OPTIONS] [COMMAND]
```

## Global Options

| Option | Short | Description |
|--------|-------|-------------|
| `--config <FILE>` | `-c` | Configuration file path |
| `--help` | `-h` | Show help message |
| `--version` | `-V` | Show version |

## Commands

### start

Start the web server.

```bash
veloserve start [OPTIONS]
```

**Options:**

| Option | Description | Default |
|--------|-------------|---------|
| `--root <DIR>` | Serve this directory for every domain, without a configuration file and without caching | none |
| `--listen <ADDR>` | Address to use with `--root`: `IP:port` or `unix:/path/to.sock` | `0.0.0.0:8080` |
| `--pid-file <PATH>` | PID file location | `/var/run/veloserve.pid` |

VeloServe stays in the foreground. Use systemd to run it in the background. A
server started with `--root` writes no PID file: stop it with Ctrl+C.

**Examples:**

```bash
# Start with defaults
veloserve start

# Quick start with root directory
veloserve start --root /var/www/html

# Start on custom port
veloserve start --root /var/www --listen 0.0.0.0:3000

# Start with config file
veloserve --config /etc/veloserve/veloserve.toml start
```

### stop

Stop the running server.

```bash
veloserve stop
```

Sends SIGTERM to the running server process.

### restart

Restart the server.

```bash
veloserve restart
```

Equivalent to `stop` followed by `start`.

### status

Show server status.

```bash
veloserve status
```

**Output:**

```
VeloServe Status
================
Status: Running
PID: 12345
```

### config

Configuration management commands.

#### config test

Test configuration file for errors.

```bash
veloserve config test [--config <FILE>]
```

**Example:**

```bash
veloserve config test --config /etc/veloserve/veloserve.toml
# Prints the main settings, then: ✓ Configuration test passed.
```

#### config show-default

Print default configuration template.

```bash
veloserve config show-default > veloserve.toml
```

#### config reload

Reload configuration without restart (graceful).

```bash
veloserve config reload
```

Sends SIGHUP to the running server. The file is checked first; if it is invalid, the command fails and nothing is
reloaded. The running server is found through the PID file (`--pid-file`), or
given with `--pid`.

### cache

Cache management commands.

#### cache stats

These commands talk to the running server through its control API. They need an
API token, from `--api-token` or `VELOSERVE_API_TOKEN`, and contact
`http://127.0.0.1:8080` unless `--api` names another address, such as
`--api unix:/run/veloserve/http.sock`.

Show cache statistics.

```bash
veloserve cache stats
```

**Output:**

```
Cache Statistics
================
Cache:        on
Entries:      4521 in memory
Memory:       156.2 of 512.0 MB
Memory layer: 115678 hits, 7023 misses
Disk/Redis:   310 hits, 6713 misses
Hit rate:     89.4%
```

#### cache purge

Purge cache entries. Give exactly one of these options:

```bash
# Purge all
veloserve cache purge --all

# Purge specific domain
veloserve cache purge --domain example.com

# Purge by tag
veloserve cache purge --tag "category_5"
```

To purge a single page, use the API:
`POST /api/v1/cache/purge?domain=example.com&path=/shop`.

#### cache warm

Warm up cache via the internal `/api/v1/cache/warm` queue.

The queue is part of the control API, so the call needs the server's API token —
pass `--api-token` or export `VELOSERVE_API_TOKEN`.

```bash
export VELOSERVE_API_TOKEN="a-generated-secret"
veloserve cache warm --url https://example.com/
veloserve cache warm --urls warm-targets.txt --api http://127.0.0.1:8080
veloserve cache warm --deterministic --api http://127.0.0.1:8080

# Or pass the token explicitly
veloserve cache warm --url https://example.com/ --api-token "a-generated-secret"
```

## Examples

### Development

```bash
# Quick dev server
veloserve start --root ./public --listen 127.0.0.1:8000

# With debug logging
RUST_LOG=debug veloserve start --root ./public
```

### Production

```bash
# Start with production config
veloserve --config /etc/veloserve/production.toml start

# Check status
veloserve status

# Graceful reload after config change
veloserve config reload

# View cache stats
veloserve cache stats
```

### WordPress

```bash
# Test WordPress config
veloserve config test --config /etc/veloserve/wordpress.toml

# Start WordPress server
veloserve --config /etc/veloserve/wordpress.toml start

# Purge a WordPress site after an update
veloserve cache purge --domain example.com
```

### Troubleshooting

```bash
# Verbose output
RUST_LOG=veloserve=debug veloserve start

# Test config
veloserve config test

# Check the PHP binary
php-cgi -v
```

## Exit Codes

| Code | Description |
|------|-------------|
| 0 | Success |
| 1 | The command failed; the message says why |
| 2 | Unknown command or option |

## Signals

| Signal | Action |
|--------|--------|
| `SIGTERM` | Stop; requests in progress are cut off |
| `SIGINT` (Ctrl+C) | Stop; requests in progress are cut off |
| `SIGHUP` | Reload configuration |

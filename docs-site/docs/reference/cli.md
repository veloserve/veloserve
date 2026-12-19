# CLI Reference

VeloServe command-line interface reference.

## Usage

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

| Option | Description | Default |
|--------|-------------|---------|
| `--root <DIR>` | Serve this directory for every domain, without a configuration file and without caching | none |
| `--listen <ADDR>` | Address to use with `--root`: `IP:port` or `unix:/path/to.sock` | `0.0.0.0:8080` |
| `--pid-file <PATH>` | PID file location | `/var/run/veloserve.pid` |

VeloServe stays in the foreground. Use systemd to run it in the background. A
server started with `--root` writes no PID file: stop it with Ctrl+C.

```bash
# Quick start
veloserve start --root /var/www/html

# Custom port
veloserve start --root /var/www --listen 0.0.0.0:3000

# With config file
veloserve --config /etc/veloserve/veloserve.toml start
```

### stop

Stop the running server (sends SIGTERM).

```bash
veloserve stop
```

### restart

Restart the server (stop + start).

```bash
veloserve restart
```

### status

Show server status.

```bash
veloserve status
```

### config

Configuration management commands.

```bash
# Test config for errors
veloserve config test [--config <FILE>]

# Print default config template
veloserve config show-default

# Reload config without restart
veloserve config reload

# Convert Apache config
veloserve config convert-apache --input <FILE> --output <FILE> [--vhosts-only]
```

### cache

Cache management commands. They use the control API of the running server, so they
need an API token, from `--api-token` or `VELOSERVE_API_TOKEN`. Use `--api` if the
server does not listen on `http://127.0.0.1:8080`.

```bash
# Show cache statistics
veloserve cache stats

# Purge all cache
veloserve cache purge --all

# Purge by domain
veloserve cache purge --domain example.com

# Purge by tag
veloserve cache purge --tag "category_5"

# Warm specific URLs
veloserve cache warm --url https://example.com/

# Warm from a file
veloserve cache warm --urls warm-targets.txt --api http://127.0.0.1:8080

# Trigger deterministic warm strategy
veloserve cache warm --deterministic --api http://127.0.0.1:8080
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

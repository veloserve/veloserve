# CLI Reference

VeloServe command-line interface reference, for version 1.0.7.

!!! warning "These commands do not work in 1.0.7"
    `stop`, `restart`, `status`, `config reload`, `cache stats` and `cache purge` do
    not reach the running server. **`cache purge` reports success but purges
    nothing.** Use systemd and the [control API](../configuration/cache.md#cache-management-api)
    as shown below. All six work from 1.1.0.

## Usage

```bash
veloserve [OPTIONS] [COMMAND]
```

## Global Options

| Option | Short | Description |
|--------|-------|-------------|
| `--config <FILE>` | `-c` | Configuration file path. Put it before the command |
| `--verbose` | `-v` | Show debug messages |
| `--help` | `-h` | Show help message |
| `--version` | `-V` | Show version |

## Commands

### start

Start the web server.

```bash
veloserve start [OPTIONS]
```

VeloServe stays in the foreground. Use systemd to run it in the background.

```bash
veloserve --config /etc/veloserve/veloserve.toml start
```

!!! note "From 1.1.0"
    `--root` and `--listen` serve a folder without a configuration file, and
    `--pid-file` sets where the process ID is written.

### Stop, restart and status

```bash
systemctl stop veloserve
systemctl restart veloserve
systemctl status veloserve
```

### config

Configuration management commands.

```bash
# Check that the config can be read
veloserve --config /etc/veloserve/veloserve.toml config validate

# The same, and show the main settings
veloserve --config /etc/veloserve/veloserve.toml config test

# Print default config template
veloserve config show-default

# Convert Apache config
veloserve config convert-apache --input <FILE> --output <FILE> [--vhosts-only]
```

### cache

```bash
# Warm specific URLs
veloserve cache warm --url https://example.com/

# Warm from a file
veloserve cache warm --urls warm-targets.txt --api http://127.0.0.1:8080

# Warm the usual pages of every site
veloserve cache warm --deterministic --api http://127.0.0.1:8080
```

`cache warm` needs an API token, from `--api-token` or `VELOSERVE_API_TOKEN`. Use
`--api` if the server does not listen on `http://127.0.0.1:8080`.

To see statistics or purge, use the API:

```bash
AUTH="Authorization: Bearer $VELOSERVE_API_TOKEN"
curl -H "$AUTH" http://127.0.0.1:8080/api/v1/cache/stats
curl -H "$AUTH" -X POST "http://127.0.0.1:8080/api/v1/cache/purge?domain=example.com"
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
| `SIGHUP` | Stops the server in 1.0.7. From 1.1.0 it reloads the configuration |

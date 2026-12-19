# Logging

VeloServe writes its log to standard output. There is no `[logging]` section, no
log file setting and no access log.

## Viewing the log

With systemd:

```bash
journalctl -u veloserve -f
```

To write it to a file instead, add this to the `[Service]` section of the unit:

```ini
StandardOutput=append:/var/log/veloserve/veloserve.log
StandardError=append:/var/log/veloserve/veloserve.log
```

## Log level

The default is `info`. Use `--verbose` for debug messages, or `RUST_LOG`:

```bash
veloserve --verbose --config /etc/veloserve/veloserve.toml
RUST_LOG=veloserve=trace veloserve --config /etc/veloserve/veloserve.toml
```

The levels are `error`, `warn`, `info`, `debug` and `trace`.

## PHP errors

PHP has its own log file:

```toml
[php]
error_log = "/var/log/veloserve/php_errors.log"
display_errors = false
```

The folder must exist, and the user VeloServe runs as must be able to write to it.

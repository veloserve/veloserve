# Environment Variables

VeloServe is configured with a [configuration file](configuration.md). It reads two
environment variables:

| Variable | Description |
|----------|-------------|
| `VELOSERVE_API_TOKEN` | A token for the `/api/v1/*` control API, accepted in addition to `[api] tokens`. The `veloserve cache` commands send it as well. |
| `RUST_LOG` | Log level, for example `veloserve=debug`. See [Logging](https://docs.veloserve.io/configuration/logging/). |

Settings such as the listen address or the number of PHP workers cannot be set
through the environment.

## Installer

`install.sh` reads:

| Variable | Description | Default |
|----------|-------------|---------|
| `VELOSERVE_VERSION` | Version to install | `latest` |
| `VELOSERVE_INSTALL_DIR` | Installation directory | `/usr/local/bin` |

## Example: systemd

```ini
[Service]
EnvironmentFile=/etc/veloserve/environment
```

Put `VELOSERVE_API_TOKEN=...` in that file and make it readable for root only, so
the token is not visible in the unit.

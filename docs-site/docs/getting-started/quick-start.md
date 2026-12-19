# Quick Start

Get VeloServe running in under 2 minutes.

!!! tip "Try it first, without installing"
    [veloserve.io/demo](https://veloserve.io/demo) runs VeloServe with PHP in your browser tab. You can see
    the page cache work, edit a PHP page and use a terminal. A second button adds the VeloPanel control
    panel with one website set up. The demo needs a current Chrome, Edge, Firefox or
    Safari. Do not measure speed there: everything is much slower than on a real server.

## One-Line Install

```bash
curl -sSL https://veloserve.io/install.sh | bash
```

This automatically:

- Detects your OS (Linux, macOS, Windows)
- Downloads the correct binary
- Installs to `/usr/local/bin`
- Creates a default config at `/etc/veloserve/veloserve.toml`

Or with wget:

```bash
wget -qO- https://veloserve.io/install.sh | bash
```

## Start Serving

### Quick Test

```bash
# Create a test directory
mkdir -p /tmp/mysite
echo '<?php phpinfo();' > /tmp/mysite/index.php
echo '<h1>Hello VeloServe!</h1>' > /tmp/mysite/index.html

# Describe the site
cat > /tmp/mysite.toml <<'EOF'
[server]
listen = "127.0.0.1:8080"

[[virtualhost]]
domain = "*"
root = "/tmp/mysite"
EOF

# Start server
veloserve --config /tmp/mysite.toml
```

Visit [http://localhost:8080](http://localhost:8080) — you should see the PHP info page.

### Using a Config File

```bash
# Start with the default config
veloserve --config /etc/veloserve/veloserve.toml

# Or specify a custom config
veloserve --config ./mysite.toml
```

!!! note "From 1.1.0"
    `veloserve start --root /tmp/mysite` serves a folder without a configuration file.

## Minimal Configuration

Create `veloserve.toml`:

```toml
[server]
listen = "0.0.0.0:8080"

[php]
enable = true

[[virtualhost]]
domain = "*"
root = "/var/www/html"
```

This gives you a working server with PHP on port 8080, serving files from `/var/www/html`.

## What's Next?

- **[Installation](installation.md)** — all installation methods (binary, source, Docker)
- **[CGI Mode](../standalone/cgi-mode.md)** — simple and portable PHP execution
- **[SAPI Mode](../standalone/sapi-mode.md)** — PHP inside the server process
- **[cPanel Integration](../cpanel/overview.md)** — replace Apache on cPanel servers
- **[Configuration Reference](../configuration/reference.md)** — every config option explained

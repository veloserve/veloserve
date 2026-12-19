# VeloServe Web Server

<p align="center">
  <img src="https://img.shields.io/badge/version-1.0.7-blue" alt="Version">
  <img src="https://img.shields.io/badge/rust-1.88%2B-orange" alt="Rust">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="License">
  <img src="https://img.shields.io/badge/php-embedded-purple" alt="PHP">
</p>

<p align="center">
  <a href="https://veloserve.io/demo"><img src="https://img.shields.io/badge/Try%20it-in%20your%20browser-c2410c" alt="Try it in your browser"></a>
  <a href="https://github.com/codespaces/new?hide_repo_select=true&ref=main&repo=veloserve/veloserve"><img src="https://img.shields.io/badge/Open%20in-GitHub%20Codespaces-blue?logo=github" alt="Open in Codespaces"></a>
  <a href="https://ona.com/#https://github.com/veloserve/veloserve"><img src="https://img.shields.io/badge/Open%20in-Ona-ff6b35?logo=cloud" alt="Open in Ona"></a>
</p>

A web server written in Rust, built as an alternative to LiteSpeed, Nginx and Apache. It runs PHP without PHP-FPM, has a page cache built in, and comes with a cache plugin for WordPress.

> **Upgrade to 1.0.7.** Up to 1.0.6, anyone could read files outside the website's folder and use the control API without a token. Read the [changelog](https://docs.veloserve.io/changelog/) first: the API and the WordPress plugin now need a token.
>
> This page describes version 1.0.7. What only works in the next version is marked "from 1.1.0".

---

## 🧪 Try It in Your Browser

**[veloserve.io/demo](https://veloserve.io/demo)** runs VeloServe with PHP in a browser tab, on a small Linux system that [unkernel](https://github.com/pithings/unkernel) starts there. You need no account and install nothing.

See the page cache work, edit a PHP page, and use a root terminal. A second button adds VeloPanel, our proprietary hosting control panel, with one website set up.

The first start downloads about 17 MB, or 23 MB with VeloPanel, and needs a current Chrome, Edge, Firefox or Safari. Do not measure speed there: everything is much slower than on a real server.

---

## 🚀 Quick Install (One Command!)

```bash
curl -sSL https://veloserve.io/install.sh | bash
```

**Or using wget:**
```bash
wget -qO- https://veloserve.io/install.sh | bash
```

**Then start serving:**
```bash
# Quick test
mkdir -p /tmp/www && echo '<?php phpinfo();' > /tmp/www/index.php
cat > /tmp/www.toml <<'EOF'
[server]
listen = "127.0.0.1:8080"

[[virtualhost]]
domain = "*"
root = "/tmp/www"
EOF
veloserve --config /tmp/www.toml

# Visit http://localhost:8080
```

> 📦 **Pre-built binaries available for:** Linux (x64, ARM64), macOS (x64, Apple Silicon), Windows
> 
> 🔧 **No Rust installation required!** The installer downloads the right binary for your system.

---

## 📥 Quick Run with Pre-built Binaries

Don't want to compile? Download a pre-built binary for your platform:

### Download Links

| Platform | Architecture | Download | Notes |
|----------|--------------|----------|-------|
| **Linux** | x86_64 | [veloserve-linux-x86_64.tar.gz](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-unknown-linux-gnu.tar.gz) | Standard build (PHP-CGI) |
| **Linux** | x86_64 | [veloserve-linux-x86_64-php-embed.tar.gz](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-unknown-linux-gnu-php-embed.tar.gz) | PHP embedded in the server |
| **Linux** | ARM64 | [veloserve-linux-arm64.tar.gz](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-aarch64-unknown-linux-gnu.tar.gz) | Raspberry Pi, AWS Graviton |
| **macOS** | Intel | [veloserve-macos-x86_64.tar.gz](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-apple-darwin.tar.gz) | Intel Macs |
| **macOS** | Apple Silicon | [veloserve-macos-arm64.tar.gz](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-aarch64-apple-darwin.tar.gz) | M1/M2/M3 Macs |
| **Windows** | x86_64 | [veloserve-windows-x86_64.zip](https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-pc-windows-msvc.zip) | Windows 10/11 |

### Quick Start by Platform

**Linux / macOS:**
```bash
# Download and extract (example for Linux x86_64)
curl -LO https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-unknown-linux-gnu.tar.gz
tar -xzf veloserve-v1.0.7-x86_64-unknown-linux-gnu.tar.gz

# Make executable and run
chmod +x veloserve
./veloserve --help

# Start with your configuration (see "Configuration" below)
./veloserve --config veloserve.toml
```

**Windows (PowerShell):**
```powershell
# Download
Invoke-WebRequest -Uri "https://github.com/veloserve/veloserve/releases/download/v1.0.7/veloserve-v1.0.7-x86_64-pc-windows-msvc.zip" -OutFile "veloserve.zip"

# Extract
Expand-Archive -Path "veloserve.zip" -DestinationPath "."

# Run
.\veloserve.exe --help
.\veloserve.exe --config veloserve.toml
```

### PHP Embed vs Standard Build

| Build | Use Case | Requirements |
|-------|----------|--------------|
| **Standard** | Most sites | `php-cgi` installed |
| **PHP Embed** | PHP inside the server process | `libphp-embed` installed |

For PHP Embed builds, install the PHP embed library:
```bash
# Ubuntu/Debian
sudo apt install libphp-embed

# Then run with embed mode
./veloserve --config mysite.toml  # Set mode = "embed" in config
```

---

## ⚡ Quick Start (Cloud Development)

**No local setup required!** Start developing instantly in your browser with **Ona.com** or **GitHub Codespaces**.

### 🟠 Option 1: Ona.com

[![Open in Ona](https://img.shields.io/badge/Open%20in-Ona-ff6b35?style=for-the-badge&logo=cloud)](https://ona.com/#https://github.com/veloserve/veloserve)

1. **Click the button above** to launch the Ona environment
2. **Wait ~2-3 minutes** for the environment to build (Rust + PHP pre-installed)
3. **Start VeloServe:**
   ```bash
   make run
   ```
4. **Open the port:**
   - Look at the **Ports panel** (bottom of the screen)
   - Find port `8080` 
   - Click the 🌐 **globe icon** or the **address** to open in browser
   - If not visible, click **Make Public** to expose the port
5. ✅ **VeloServe is running!**

> **💡 Ona.com Port Forwarding:** Ona automatically creates a public URL like:
> `https://8080--YOUR-WORKSPACE-ID.eu-central-1-01.gitpod.dev`
> This URL is accessible from anywhere and forwards to your VeloServe instance.

### 🔵 Option 2: GitHub Codespaces

[![Open in GitHub Codespaces](https://github.com/codespaces/badge.svg)](https://github.com/codespaces/new?hide_repo_select=true&ref=main&repo=veloserve/veloserve)

1. **Click the button above** (or go to **Code** → **Codespaces** → **Create codespace**)
2. **Wait ~2 minutes** for setup to complete
3. **Start VeloServe:**
   ```bash
   make run
   ```
4. **Click the Ports tab** → Click the 🌐 globe icon next to port `8080`
5. ✅ **VeloServe is running!**

### Test Your Instance

Once the server is running, try these endpoints:

| Endpoint | Description |
|----------|-------------|
| `/` | Static HTML welcome page |
| `/health` | Health check (returns "OK") |
| `/api/v1/status` | Server status JSON (requires an API token) |
| `/index.php` | PHP test page |
| `/info.php` | PHP configuration info |

---

## 🌐 Optional: WordPress Demo

**Want to test VeloServe with a real WordPress site?** You can optionally install WordPress after your environment starts.

### Install WordPress (Ona.com or Codespaces)

After your environment is running, simply run:

```bash
make wordpress
```

This will:
- ✅ Download WordPress automatically
- ✅ Configure SQLite database (no MySQL needed!)
- ✅ Start VeloServe with WordPress
- ✅ Open the WordPress installation wizard

### Step-by-Step WordPress Demo

| Step | Ona.com | GitHub Codespaces |
|------|---------|-------------------|
| 1. Open environment | [Open in Ona](https://ona.com/#https://github.com/veloserve/veloserve) | [Open in Codespaces](https://github.com/codespaces/new?hide_repo_select=true&ref=main&repo=veloserve/veloserve) |
| 2. Wait for build | ~2-3 minutes | ~2 minutes |
| 3. Install WordPress | `make wordpress` | `make wordpress` |
| 4. Open browser | Click 🌐 on port 8080 | Click 🌐 on port 8080 |
| 5. Complete setup | WordPress wizard appears! | WordPress wizard appears! |

### WordPress Demo Features

- ✅ **No MySQL Required** - Uses SQLite for easy demo
- ✅ **Pre-configured** - Works out of the box
- ✅ **Auto URL Detection** - Works with port forwarding
- ✅ **Debug Mode** - See errors during development

### Available Commands

```bash
# Basic VeloServe (no WordPress)
make run

# VeloServe + WordPress
make wordpress

# Setup WordPress without starting server
make wordpress-setup

# Run tests
make test
```

### WordPress Configuration

When running with WordPress, VeloServe uses this optimized configuration:

```toml
[[virtualhost]]
domain = "*"
root = "/var/www/wordpress"
platform = "wordpress"

[virtualhost.cache]
enable = true
ttl = 3600
exclude = ["/wp-admin/*", "/wp-login.php"]
```

---

## 🖥️ Local Development

If you prefer local development:

```bash
# Clone the repository
git clone https://github.com/veloserve/veloserve.git
cd veloserve

# Install Rust (if not installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Install PHP (Ubuntu/Debian)
sudo apt install php-cgi php-cli php-mysql php-curl php-gd php-mbstring php-xml php-zip

# Build
cargo build

# Run
make run
# or: RUST_LOG=info cargo run -- --config veloserve.toml

# Test
curl http://localhost:8080/health
curl http://localhost:8080/index.php

# The control API needs a token (see "REST API" below)
export VELOSERVE_API_TOKEN="a-generated-secret"
curl -H "Authorization: Bearer $VELOSERVE_API_TOKEN" \
  http://localhost:8080/api/v1/status
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for detailed development instructions.

---

## 🚀 Core Philosophy

- **No PHP-FPM to manage** - VeloServe runs PHP itself, through `php-cgi` or embedded
- **Caching built in** - Pages are cached by the server and purged by tag, domain or path
- **Simple deployment** - One binary and one configuration file

---

## 🐘 Two Ways to Run VeloServe

VeloServe has **two main PHP execution modes**. A third, socket mode, is described [below](#1-integrated-php). Choose based on your needs:

### 🔵 Mode 1: CGI Mode (Simple & Portable)

```bash
# Standard build - works everywhere PHP is installed
cargo build --release

# Run with php-cgi
./target/release/veloserve --config veloserve.toml
```

**Architecture:**
```
┌─────────────────────────────────────┐
│         VeloServe (Rust)            │
│  ┌─────────────────────────────┐    │
│  │   HTTP Server (Hyper)       │    │
│  └──────────┬──────────────────┘    │
│             │ spawn process         │
│  ┌──────────▼──────────────────┐    │
│  │   php-cgi (external)        │    │
│  │   - Process pool with       │    │
│  │     semaphore limiting      │    │
│  │   - POST body via stdin     │    │
│  │   - Full CGI environment    │    │
│  └─────────────────────────────┘    │
└─────────────────────────────────────┘
```

| Pros | Cons |
|------|------|
| ✅ Simple setup | ⚠️ A new process for every request |
| ✅ Works with any PHP | ⚠️ Slower for uncached pages |
| ✅ All extensions work | ⚠️ Requires php-cgi installed |
| ✅ Easy debugging | |

---

### 🚀 Mode 2: Embedded SAPI Mode (In-Process PHP)

```bash
# Install PHP embed library (Ubuntu/Debian)
sudo apt install php-dev libphp-embed libxml2-dev libsodium-dev libargon2-dev

# Build with embedded PHP - PHP is INSIDE VeloServe!
cargo build --release --features php-embed

# Run - no external PHP needed!
./target/release/veloserve --config veloserve.toml
```

**Architecture:**
```
┌─────────────────────────────────────┐
│         VeloServe (Rust)            │
│  ┌─────────────────────────────┐    │
│  │   HTTP Server (Hyper)       │    │
│  └──────────┬──────────────────┘    │
│             │ FFI call              │
│  ┌──────────▼──────────────────┐    │
│  │   libphp.so (embedded)      │    │
│  │   - PHP runs in-process     │    │
│  │   - No fork/exec overhead   │    │
│  │   - One PHP worker thread   │    │
│  └─────────────────────────────┘    │
└─────────────────────────────────────┘
```

| Pros | Cons |
|------|------|
| 🚀 No new process per request | 📋 Requires libphp-embed |
| 🚀 No `php-cgi` needed | 📋 PHP version fixed when compiling |
| | 📋 Runs one PHP request at a time |

---

### 🛠️ Which Mode Should I Use?

| Use Case | Recommended Mode |
|----------|------------------|
| Development / Testing | CGI Mode |
| Production, mostly cached pages | Either |
| Many uncached PHP requests at once | CGI Mode (uses several processes) |
| Short PHP requests, one after another | **SAPI Mode** |
| Serverless / Lambda | CGI Mode |
| Docker containers | Either |

---

## ✨ Key Features

### 1. Integrated PHP

- **CGI mode**: runs `php-cgi`, with a limit on concurrent processes. Works with any installed PHP version
- **Socket mode**: `vephp`, a separate worker, runs PHP as another user and only inside the directories you allow
- **SAPI mode**: `libphp` embedded in the server, on its own PHP thread
- Execution time and memory limits, and a configurable `error_log`

### 2. Built-in Page Cache

- Two layers: memory with a size limit, and disk or Redis behind it
- Purge everything, or by tag, domain or path, through the [REST API](#rest-api)
- Only anonymous `GET` requests for HTML pages are cached. Requests with a login, session or WooCommerce cookie, or with a query string, always reach PHP
- `Set-Cookie`, `Cache-Control: private` and `no-store` keep a page out of the cache
- Per virtual host: lifetime and excluded paths; from 1.1.0 also request headers to vary on
- Cache warming, on a schedule or on request

### 3. WordPress

- Runs WordPress, including the dashboard, sessions and permalinks
- The [VeloServe Cache plugin](wordpress-plugin/README.md) purges pages when content changes

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
platform = "wordpress"

[virtualhost.cache]
enable = true
ttl = 3600
exclude = ["/wp-admin/*", "/wp-login.php", "/cart/*", "/checkout/*", "/my-account/*"]
```

### 4. Server

- HTTP/1.1, and TLS 1.2 and 1.3 with a certificate per virtual host
- Files outside the document root, hidden files and PHP source are not served

Finished, and coming with 1.1.0:

- HTTP/2 and Unix sockets
- Configuration reload without dropping connections
- Limits for connections, request time and body size
- Custom error pages
- `veloserve stop`, `restart`, `status`, `cache purge` and `cache stats`
- Images and downloads sent by PHP. In 1.0.7 these arrive damaged in CGI and socket mode

Not built yet, and listed in the [roadmap](#️-development-roadmap): HTTP/3, automatic certificates, ESI, a Magento module, and request filtering (WAF).

---

## 🏗️ Architecture

### Core Server Engine

**Technology Stack:**
- **Rust** - Memory safety, performance, async I/O
- **Tokio** - Async runtime
- **Hyper** - HTTP
- **rustls** - TLS implementation

### PHP Integration

```
VeloServe → php-cgi process (CGI mode)
VeloServe → Unix socket → vephp → php-cgi process (socket mode)
VeloServe → libphp in the same process (SAPI mode)
```

### Cache Architecture

```
┌─────────────────────────────────────┐
│      HTTP Request Handler           │
└──────────────┬──────────────────────┘
               │
       ┌───────▼────────┐
       │  Cache Lookup  │
       └───────┬────────┘
               │
        ┌──────▼─────────┐
        │  Cache Hit?    │
        └──┬────────┬────┘
           │        │
         Yes       No
           │        │
    ┌──────▼──┐    │
    │ Serve   │    │
    │ Cached  │    │
    └─────────┘    │
                   │
            ┌──────▼────────┐
            │  PHP Handler  │
            └──────┬────────┘
                   │
            ┌──────▼────────┐
            │ Store in Cache│
            └──────┬────────┘
                   │
            ┌──────▼────────┐
            │ Return Response│
            └───────────────┘
```

**Cache Storage:**
- Memory: hash map, the least recently used pages are removed first
- Second layer: files on disk, or Redis (large pages are compressed there)
- Cache key: host and path

---

## ⚙️ Configuration

VeloServe uses TOML for configuration:

```toml
[server]
listen = "0.0.0.0:80"
listen_ssl = "0.0.0.0:443"
workers = "auto"  # CPU count

[php]
version = "8.2"
workers = 16
memory_limit = "256M"
max_execution_time = 30

[cache]
enable = true
storage = "memory"  # memory, redis, disk
memory_limit = "2G"
default_ttl = 3600
warm_enabled = true
warm_schedule_secs = 300
warm_max_concurrency = 4

[ssl]
cert = "/etc/veloserve/ssl/cert.pem"
key = "/etc/veloserve/ssl/key.pem"

[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
platform = "wordpress"

[virtualhost.cache]
enable = true
ttl = 7200
```

---

## 📊 Performance

We have not published benchmarks yet, so this page makes no speed claims. To
measure your own setup, install [wrk](https://github.com/wg/wrk) and run:

```bash
make bench-http
```

---

## 🔒 Security Features

1. **Requests**
   - Paths and symlinks cannot leave the virtual host's document root
   - Hidden files and PHP source are not served
   - No limits for connections, request time and body size before 1.1.0: set them in a proxy in front
   - The control API needs a token

2. **TLS**
   - TLS 1.2 and 1.3 only, with forward secrecy
   - Session resumption
   - Certificates come from files you provide

3. **PHP**
   - Execution timeout and memory limit
   - Any php.ini setting through `[php] ini_settings`, such as `disable_functions` or `open_basedir`
   - `vephp` runs only scripts inside the directories you allow

---

## 🛠️ API & Management

### REST API

The `/api/v1/*` control API purges caches, queues crawls and registers sites, so
it requires a bearer token. Set one in `veloserve.toml`:

```toml
[api]
tokens = ["a-generated-secret"]
```

On cPanel the WHM plugin manages this list (*WHM → VeloServe → Settings → API
Tokens*). You can also export `VELOSERVE_API_TOKEN`, which is accepted alongside
the configured list and keeps the secret out of a world-readable config file. **Until a token is configured, every
`/api/v1/*` request is refused with `503`** — the API is served on the same
listener as your sites, so it cannot be left open. Requests without a matching
token get `401`. `/health` and `/healthz` stay public.

```bash
curl -H "Authorization: Bearer $VELOSERVE_API_TOKEN" \
  http://127.0.0.1:8080/api/v1/status
```

```bash
# Cache management
GET  /api/v1/cache/config
GET  /api/v1/cache/stats
POST /api/v1/cache/purge
POST /api/v1/cache/purge?domain=example.com
POST "/api/v1/cache/purge?domain=example.com&path=/shop"
POST /api/v1/cache/purge?tag=category_5
POST /api/v1/cache/warm?url=/&url=/shop
POST /api/v1/cache/warm
POST /api/v1/cache/invalidate

# Server control
GET  /api/v1/status
GET  /api/v1/workers

# Analytics
GET  /api/v1/metrics
```

To apply a changed configuration, restart the server. Do not send `SIGHUP`: it stops version 1.0.7.

Page-cache responses include `X-Cache: HIT` or `X-Cache: MISS`. By default, only anonymous `GET/HEAD` HTML responses are cached, while requests with auth/session cookies or query strings are bypassed.

### CLI Tool

```bash
# Cache warming (needs a token: --api-token or VELOSERVE_API_TOKEN)
veloserve cache warm --url=https://example.com/ --url=https://example.com/shop
veloserve cache warm --urls=warm-targets.txt --api=http://127.0.0.1:8080
veloserve cache warm --deterministic --api=http://127.0.0.1:8080

# Configuration
veloserve config validate
veloserve config test

# Start in the foreground
veloserve --config veloserve.toml
```

In 1.0.7, `cache purge` and `cache stats` do not reach the server; use the REST API. Stop and restart with systemd.

---

## 🐘 PHP Support

VeloServe has **integrated PHP support** - no PHP-FPM required! It runs the `php-cgi` installed on your system, or PHP embedded in the server.

### Quick Setup

```bash
# Install PHP with common extensions (Ubuntu/Debian)
sudo apt install php-cgi php-cli php-mysql php-curl php-gd php-mbstring \
    php-xml php-zip php-intl php-bcmath php-soap php-opcache

# Configure VeloServe to use PHP
# Edit veloserve.toml:
[php]
enable = true
binary_path = "/usr/bin/php-cgi"
memory_limit = "256M"
```

### Verify PHP is Working

```bash
# Start VeloServe
./veloserve --config veloserve.toml

# Test PHP
curl http://localhost:8080/info.php
```

### Full Documentation

See **[docs/PHP_EXTENSIONS.md](docs/PHP_EXTENSIONS.md)** for:
- Complete extension list for WordPress/Magento 2
- Installation guides for all distributions
- Performance tuning tips
- Troubleshooting guide

---

## 📦 Installation

### From Source (Rust)

```bash
# Clone the repository
git clone https://github.com/veloserve/veloserve.git
cd veloserve
git checkout v1.0.7

# Build release binary
cargo build --release

# Install
sudo cp target/release/veloserve /usr/local/bin/
```

---

## 🗺️ Development Roadmap

### Phase 1: MVP ✅
- [x] Core HTTP server (HTTP/1.1)
- [x] HTTP/2 (from 1.1.0)
- [x] Integrated PHP support (CGI mode)
- [x] PHP embed SAPI mode
- [x] WordPress full support (login, dashboard, sessions)
- [x] Configuration system (TOML)
- [x] PHP error logging configuration
- [x] Basic page caching
- [x] Basic CLI tools

### Phase 2: Enhanced Caching ✅
- [x] Multi-layer cache system
- [x] Cache tagging and smart invalidation
- [x] Cache invalidation API for Magento 2
- [x] Redis integration
- [x] Cache warming/preloading
- [x] WordPress plugin

### Phase 3: Production Ready
- [x] REST API
- [x] Configuration reload (from 1.1.0)
- [x] Unix domain sockets (from 1.1.0)
- [x] Basic metrics
- [ ] Automatic certificates (Let's Encrypt) and OCSP stapling
- [ ] Request filtering (WAF) and per-IP rate limiting
- [ ] HTTP/3 (QUIC) support
- [ ] Byte ranges and `sendfile()` for static files
- [ ] Published benchmarks
- [ ] Packages for Debian/Ubuntu and RHEL, and a Docker image

### Phase 4: Advanced Features
- [ ] Multi-PHP version support
- [ ] Magento 2 module with ESI
- [ ] Object cache
- [ ] CDN integration
- [ ] Geographic routing and blocking
- [ ] Load balancing
- [ ] Cluster mode
- [ ] Advanced analytics

---

## 📁 Repository Structure

```
veloserve/
├── src/
│   ├── main.rs           # Entry point
│   ├── lib.rs            # Library exports
│   ├── server/           # HTTP server implementation
│   ├── php/              # PHP integration
│   ├── cache/            # Caching engine
│   ├── config/           # Configuration system
│   └── cli/              # CLI tools
├── tests/                # Test suites
├── examples/             # Example configurations
├── docs/                 # Documentation
├── cpanel/               # cPanel/WHM plugin
├── wordpress-plugin/     # WordPress cache plugin
├── Cargo.toml            # Rust dependencies
└── README.md             # This file
```

---

## 🧪 Testing

```bash
# Run all tests
cargo test

# Run with logging
RUST_LOG=debug cargo test
```

---

## 📄 License

VeloServe is open source software licensed under the [MIT License](LICENSE).

---

## 🤝 Contributing

Contributions are welcome! Please read our contributing guidelines before submitting PRs.

1. Fork the repository
2. Create your feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

---

## 📞 Contact & Community

- **Repository**: [github.com/veloserve/veloserve](https://github.com/veloserve/veloserve)
- **Documentation**: [docs.veloserve.io](https://docs.veloserve.io)
- **Discord**: [discord.gg/veloserve](https://discord.gg/veloserve)

---

<p align="center">
  Built with ❤️ in Rust
</p>

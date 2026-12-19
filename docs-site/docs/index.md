# VeloServe Documentation

Welcome to the official documentation for **VeloServe** — a web server written in Rust that runs PHP without PHP-FPM and has a page cache built in.

VeloServe can run as a standalone server in CGI or SAPI mode, or as a **drop-in Apache replacement on cPanel servers** with full WHM integration.

---

## Choose Your Path

<div class="grid cards" markdown>

-   :material-play-circle:{ .lg .middle } **Try It in Your Browser**

    ---

    Run VeloServe with PHP in a browser tab, alone or with VeloPanel. No account, nothing to install.

    [:octicons-arrow-right-24: Start the demo](https://veloserve.io/demo)

-   :material-lightning-bolt:{ .lg .middle } **Quick Start**

    ---

    Get VeloServe running in under 2 minutes with the one-line installer.

    [:octicons-arrow-right-24: Quick Start](getting-started/quick-start.md)

-   :material-cog:{ .lg .middle } **Standalone CGI**

    ---

    Simple and portable — works everywhere with any `php-cgi` binary.

    [:octicons-arrow-right-24: CGI Mode](standalone/cgi-mode.md)

-   :material-rocket-launch:{ .lg .middle } **Standalone SAPI**

    ---

    PHP runs inside the server process, without a new process per request.

    [:octicons-arrow-right-24: SAPI Mode](standalone/sapi-mode.md)

-   :material-server:{ .lg .middle } **cPanel Integration**

    ---

    Replace Apache on cPanel servers. WHM plugin, AutoSSL, hook auto-sync.

    [:octicons-arrow-right-24: cPanel Overview](cpanel/overview.md)

</div>

## Key Features

| Feature | Description |
|---------|-------------|
| **Rust Core** | Memory-safe, async I/O with Tokio and Hyper |
| **PHP without PHP-FPM** | Through `php-cgi`, the `vephp` worker, or embedded in the server |
| **Page cache** | In memory and on disk or Redis, purged by tag, domain or page |
| **REST API** | Purge, warm and inspect the cache, protected by a token |
| **TLS** | TLS 1.2 and 1.3 with a certificate per domain. HTTP/2 comes with 1.1.0 |
| **cPanel Integration** | One-click Apache swap, WHM management UI, cPanel hook auto-sync |
| **WordPress & Magento** | WordPress cache plugin, and an invalidation API for Magento |

## Quick Install

```bash
curl -sSL https://veloserve.io/install.sh | bash
```

These pages describe version 1.0.7. What only works in the next version is marked
"From 1.1.0". See the [changelog](changelog.md).

## Links

- [GitHub Repository](https://github.com/veloserve/veloserve)
- [Website](https://veloserve.io)
- [Releases](https://github.com/veloserve/veloserve/releases)

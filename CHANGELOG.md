# Changelog

## Unreleased

### Fixed

- **HTTP/2 is now actually negotiated on HTTPS connections.** The server has advertised HTTP/2 since the first release — the README feature list and roadmap, the crate docs and the docs-site SSL page all claim it — but `build_tls_config` never set `alpn_protocols`, so rustls offered no ALPN at all and no client ever asked for h2. The TLS accept loop then served every connection with `http1::Builder` regardless. The HTTPS listener now advertises `h2` and `http/1.1` and dispatches each connection to `http2::Builder` or `http1::Builder` based on what ALPN settled on. Clients that send no ALPN extension continue to be served HTTP/1.1.
- Removed `Server::run_h2`, a cleartext HTTP/2 accept loop that carried `#[allow(dead_code)]` and had no callers anywhere in the tree. It took a plain `TcpListener`, so it could only ever have served h2c, which nothing configures; the HTTPS loop above now covers HTTP/2 properly.
- Ordinary HTTP/2 client disconnects no longer log at error level. `is_connection_closed_error` only unwrapped one layer and looked for an `io::Error`, but hyper delivers HTTP/2 failures as an `h2::Error` whose `source()` is always empty, so the io error underneath was unreachable. Every h2 peer that hung up would have logged `TLS connection error` — on a protocol that multiplexes, that is once per connection at error level. Clean `GOAWAY`/`RST_STREAM` with `NO_ERROR` or `CANCEL` is now recognised as a normal close too. HTTP/1.1 logging is unchanged.

### Security

- The HTTP/2 listener caps concurrent streams per connection (`SETTINGS_MAX_CONCURRENT_STREAMS = 200`). One HTTP/2 connection multiplexes many requests, so without a cap a single socket can carry unbounded in-flight requests that no connection-count limit would see. The value matches hyper's current default; hyper documents that default as unstable and asks callers to set their own, so it is now pinned explicitly rather than inherited.

### Documentation

- `docs-site/docs/configuration/ssl-tls.md` documented a `[tls]` section (`enable`, `cert_file`, `key_file`, `min_version`, `alpn`) that does not exist in the config schema. Unknown sections are ignored by the TOML parser, so a config copied from that page produced no TLS and no warning — and its `alpn` key implied ALPN was configurable and on. Replaced with a note about the real `[ssl]` section and a description of how HTTP/2 is negotiated.

### Notes for operators

- No configuration changes are required, and there is no new key. Any HTTPS listener will begin serving HTTP/2 to clients that request it, where before it silently downgraded every client to HTTP/1.1. There is currently no way to turn h2 off; if you need one, that should be an additive `[ssl]` key rather than a revert.
- The plaintext listener is unaffected and remains HTTP/1.1 only.

---

## 1.0.6 - 2026-03-08

Fixes for WHM plugin visibility, API token creation, and WordPress plugin registration so Plugin + VeloServe work end-to-end on cPanel.

### WHM plugin

- Fixed plugin not showing in WHM sidebar: added `displayname=VeloServe` and `entryurl=veloserve/veloserve.cgi` to AppConfig so the plugin appears under Plugins and the link no longer 404s (no double `/cgi/` in URL).
- Added **Settings** page with **API Tokens**: create/revoke tokens for the WordPress (and other) plugins; tokens stored in `/etc/veloserve/api-tokens.txt` and synced to `veloserve.toml` `[api] tokens`.
- Token creation uses JSON API from the UI (POST with action in body) to avoid WHM redirect issues; copy token and use in WordPress Connection.
- Fixed wording (generic "Create API token", no WordPress-only labels) and replaced em dash with hyphen to avoid encoding issues.

### VeloServe server

- Added **POST /api/v1/wordpress/register**: WordPress plugin "Register Site with VeloServe" now succeeds; returns `node_id` (from site URL hash) and `registered_at` (JSON 200). Fixes "Registration failed with status 404".

### WordPress plugin

- Endpoint discovery: auto-detect now tries **port 80** first (`http://127.0.0.1`, `http://localhost`) for cPanel/WHM, then port 8080 for standalone, so the plugin connects without "Connection refused" on cPanel.
- Connection placeholder suggests `http://127.0.0.1 (cPanel)` vs `http://127.0.0.1:8080 (standalone)`.
- Docs: clarified cPanel = port 80, standalone = 8080 for Endpoint URL.

### Release note

After merge, tag **v1.0.6** to trigger the Release workflow and publish binaries; users can then use the WordPress plugin with VeloServe on cPanel (WHM → Settings → API Tokens, then wp-admin → VeloServe → Connection).

---

## 1.0.5 - 2026-03-08

This release packages the completed WordPress plugin work from Phase 1 and Phase 2, along with the QA fixes and documentation updates that were finished on `feat/vel-18-wordpress-plugin-v1`.

### Phase 1 completed

- Added local VeloServe server API detection using `/api/v1/status`
- Added cache stats retrieval and cache purge support through the local VeloServe API client
- Added a tabbed WordPress admin shell with sidebar submenu entries and admin bar cache actions
- Added a live dashboard with connection state, server runtime status, cache visibility, quick actions, and environment details
- Added General settings for auto-detect, guest mode, server IP override, notifications, and auto purge
- Added Cache sub-tabs for Cache, TTL, Optimization, and Purge flows
- Added policy-aware purge execution using VeloServe cache purge endpoints
- Added a smart purge engine for WordPress content, theme, plugin, upgrader, and WooCommerce events
- Added CDN purge cascading with Cloudflare provider support and connection testing
- Added documentation and QA hardening for the plugin and cPanel helper workflow

### Phase 2 completed

- Added page optimization controls for CSS, JavaScript, and HTML behavior
- Added settings for minify, combine, defer, critical CSS, and prefetch hints
- Added optimization payload data to WordPress site registration requests
- Added image optimization controls for lazy loading, WebP, AVIF, compression quality, and queueing
- Added image queue processing and cache warming hooks for optimized image targets

### QA and release readiness

- Fixed purge target handling so path-based invalidation is not silently dropped
- Fixed test harness stubs needed for WordPress admin sanitization and database tooling tests
- Passed plugin flow tests, cPanel helper fixture tests, live QEMU cPanel VM validation, browser admin UI verification, uninstall cleanup, and reinstall validation
- Added docs.veloserve.io onboarding for plugin setup, endpoint/API-token discovery, and WordPress operator workflows

### Release note

After merge to production, publish fresh binaries and release artifacts together so the completed Phase 1 and Phase 2 WordPress/plugin/cache changes ship in a single release.

# Changelog

## Unreleased

### Security

- **The installer checks a signature before it installs anything.** Releases now contain a signed list of checksums, and the signing key is not stored on GitHub, so a file replaced there is refused. The installer needs `openssl` for this. If a download fails, it now stops instead of building from source; systems without a ready-made binary still build from source.

### VeloServe server

- **An edited page shows at once.** Visitors kept getting the cached page until it
  expired, up to an hour later. VeloServe now makes a page again when its PHP or
  HTML file was changed, replaced or deleted, or when a file that takes precedence
  was added, such as `index.php` next to `index.html`. Changes to files that a PHP
  script includes, such as a WordPress theme, still need a purge.
- **`veloserve cache purge` and `cache stats` work.** They reported success, or no
  numbers, without contacting the server. They now use the control API, so they
  need a token and take `--api` like `cache warm`, and fail with an error when the
  server refuses or cannot be reached. `cache purge` needs exactly one of `--all`,
  `--domain` and `--tag`.
- **Restart `vephp` together with VeloServe when upgrading.** The messages between
  them have a new encoding. Pages cached on disk or in Redis by an older release
  are ignored and stored again.
- **The page cache respects its memory limit.** Beyond 10,000 pages, older ones
  were never removed from memory. Headers, keys and tags now count towards
  `[cache] memory_limit` as well. Purging by tag also reaches pages that were
  loaded from the disk or Redis cache.
- **`/api/v1/cache/purge` refuses requests it does not understand.** A path without
  a domain, a misspelled parameter or an empty value purged the cache of every
  site. They now get `400` and purge nothing. Only a request without parameters
  purges everything.
- **PHP responses arrive complete** (#77). In CGI and socket mode, most headers
  set by PHP were dropped, and images, archives and other files sent by PHP were
  damaged. Pages that are compressed, or that vary on a header missing from the
  virtual host's `[virtualhost.cache] vary`, are no longer cached.
- **VeloServe can listen on Unix domain sockets** (#51), for use behind a local
  reverse proxy without opening a port: `listen = "unix:/run/veloserve/http.sock"`.
  `listen` also accepts a list, so TCP and Unix sockets can be used together, and
  `unix_socket_mode` sets the socket permissions. Existing configurations are
  unaffected. `veloserve cache warm --api` accepts `unix:` addresses too.
- **Uploads and PHP responses over 8 MB work with `vephp`.** They failed with an
  error page. The limit is now 1 GB, and uploads are still limited by
  `[server] max_body_size`.
- **Configuration reload works** (#52). `SIGHUP`, `systemctl reload` and
  `veloserve config reload` apply the changed configuration, including virtual
  hosts, certificates, PHP settings and listen addresses, without dropping
  connections. Cached pages of changed virtual hosts are dropped. A
  configuration that is invalid or does not work is logged and the server keeps
  the old one. Previously `SIGHUP` ended the server.
- The server now writes a PID file (`--pid-file`, default
  `/var/run/veloserve.pid`). `veloserve stop`, `restart`, `status` and
  `config reload` depend on it and never found a running server before.
- cPanel: an invalid configuration is no longer applied by restarting the
  server, which took it down. The WHM editor reports it instead.
- **`veloserve start --root <dir> --listen <address>` works.** It is the first
  command in the README and the installer, but failed with an error. It serves one
  directory without a configuration file. `--config` is now also accepted after
  the command, as in `veloserve config test --config <file>`.
- An invalid `listen` address is now reported by `veloserve config validate`.
- `GET /api/v1/metrics` now reports the real number of requests served since process start in `requests_total`. It was previously hardcoded to `0`, so the field was structurally always wrong.
- **HTTP/2 is now actually negotiated on HTTPS connections.** It was advertised
  in the docs but never offered in ALPN, and the TLS accept loop served every
  connection as HTTP/1.1. The HTTPS listener now offers `h2` and `http/1.1`;
  clients that send no ALPN extension still get HTTP/1.1. No configuration is
  needed, and the plaintext listener stays HTTP/1.1 only.
- HTTP/2 requests are routed, cached and passed to PHP by their `:authority`,
  exactly like a `Host` header, and `Cookie` headers split by the client are
  joined again before the cache and PHP see them. An HTTP/1.1 request with an
  absolute URI is now handled the same way, so its authority wins over `Host`.
- `keepalive_timeout` applies to HTTP/2: a connection with no open request for
  that long is closed, so it cannot hold a `max_connections` slot forever. Each
  HTTP/2 connection may carry at most 200 concurrent requests.
- Ordinary HTTP/2 client disconnects are logged at debug level, not error.
- Fixed the in-memory cache losing track of its size when the same page was
  stored or purged by several requests at once. The counter could drop below
  zero, after which the cache looked full and was emptied on every write.
- Removed the unused cleartext `Server::run_h2`.
- Fixed `HTTPS` and `REMOTE_ADDR` in the PHP environment: every request used to
  get `HTTPS=off` and `REMOTE_ADDR=127.0.0.1` regardless of the actual
  connection. `HTTPS` is now `on` for requests accepted on the HTTPS listener,
  and `REMOTE_ADDR` / `REMOTE_PORT` carry the real peer address and port
  (IPv4-mapped IPv6 peers are reported as plain IPv4). This unbreaks WordPress
  `is_ssl()` behind VeloServe TLS and gives security plugins the real client IP.
- `SERVER_PORT` now falls back to `443` instead of `80` on HTTPS when the `Host`
  header carries no explicit port.
- Page cache keys are now scoped by scheme, so an entry rendered for a plain
  HTTP request is no longer served to a TLS client (PHP output depends on
  `HTTPS` now that it is accurate). Existing cache entries miss once after
  upgrade; prefix-based invalidation still reaches both schemes.
- Documented that `X-Forwarded-For` / `X-Forwarded-Proto` are deliberately not
  honoured, since VeloServe has no trusted-proxy configuration.
- Fixed the page cache dropping every application-set response header on a hit. A
  cached URL now replays the `Cache-Control`, `X-Frame-Options`,
  `X-Content-Type-Options`, `ETag` and other headers the origin sent, instead of
  being security-hardened on a miss and bare on a hit.
- Cache entries gained a header field, so the on-disk and Redis entry formats
  changed. Entries written by an earlier build are rejected as a miss and
  repopulated on the next request; no operator action is needed.
- `[server] max_body_size` is now enforced. It was validated, documented and written into the generated `veloserve.toml`, but never read: every POST/PUT body on the site path and on `/api/v1/cache/invalidate`, `/api/v1/cache/warm` and `/api/v1/wordpress/register` was buffered whole with no cap. A request over the limit is now answered with **413 Payload Too Large**. A `Content-Length` over the cap is refused before the body is read, and bodies that declare no length (chunked) are cut off at the cap as they stream.
- Startup now rejects a `max_body_size` that is zero or unparsable (for example `"100 megabytes"`) instead of accepting it, since an unreadable limit would silently become a different one. `100M`, `100MB`, `512K`, `2G` and a plain byte count are all accepted.
- `max_connections`, `keepalive_timeout` and `request_timeout` are still accepted but not enforced; the docs now say so.

### vephp worker (security)

The `vephp` Unix socket was an unauthenticated "execute this file" service reachable by every local user. On the shared-hosting and cPanel deployments it targets, every tenant is a local user, so this was a cross-tenant privilege escalation. Anyone running `vephp` should upgrade.


### Fixed

- `[virtualhost.cache] vary` is now honoured. The key has been parsed since the config module was written and is advertised by `veloserve config init` and `examples/veloserve.toml`, but the cache key was built from host, path and the `x-*` scoping headers only — no request header ever entered it. A vhost configured with `vary = ["Accept-Encoding"]` therefore stored one entry per URL and served it to every client, so whichever encoding was cached first was returned to clients that never negotiated it. Configured headers now form part of the cache key.

### Notes for operators

- A vhost with no `vary` configured keeps exactly the keys it has today; existing cache entries stay readable and no cold start is introduced by upgrading.
- Values are matched case- and order-insensitively, so `gzip, deflate` and `deflate,gzip` share one entry rather than splitting the cache. Parameters are significant: `gzip;q=0` is a different variant from `gzip`, because it asks the application for a different response.
- A request that omits a listed header is its own variant, distinct from one that sends the header empty.
- Each header listed in `vary` multiplies the number of entries a URL can occupy. `Accept-Encoding` is cheap (a handful of values); a high-cardinality header such as `User-Agent` is not, and will dilute the hit rate.
- `docs/configuration.md` previously documented this setting as `vary_cookies` and `vary_headers`. Neither key has ever existed — the real key is `vary`, and the docs have been corrected.

- `[ssl] protocols` is now applied to the TLS listener. The key has been parsed, defaulted and advertised in the generated config template since the config module was written, but `build_tls_config` called `with_safe_default_protocol_versions()` and never read it. An operator who set `protocols = ["TLSv1.3"]` to satisfy a compliance requirement kept serving TLS 1.2, with nothing in the logs to say so — the worst outcome for a security setting, because it looks applied. The configured versions are now passed to rustls and logged at startup.
- A value VeloServe cannot serve is now rejected at config load instead of ignored. `protocols = ["TLSv1.1"]` previously parsed cleanly and changed nothing; it now fails startup with an error naming the value. This covers TLS 1.0/1.1 and SSLv2/v3, which rustls does not implement at all, so silently dropping them left the operator believing a legacy version was enabled when no such handshake could ever succeed. An empty list is rejected for the same reason.
- The default is unchanged (`["TLSv1.2", "TLSv1.3"]`), so a server that did not set the key behaves exactly as before. A server that *did* set it may now be serving a different — and narrower — set of versions than it was yesterday, which is what it asked for.
- `[ssl] ocsp_stapling` is still parsed and unimplemented; it is documented as such rather than changed here.
- Defaults are unchanged (`max_connections = 10000`, `keepalive_timeout = 75`), so a server that was within its documented limits behaves as before — it is now held to them. Set `keepalive_timeout = 0` to restore the previous unbounded behaviour.
- `[server] request_timeout` is still not enforced anywhere; bounding request *handling* is a separate change.

### Documentation

- `docs/configuration.md` documented a `[tls]` section (`enable`, `cert_file`, `key_file`, `min_version`, `alpn`) that does not exist in the config schema. Unknown sections are ignored by the TOML parser, so a config copied from the docs produced no TLS and no warning. Replaced with the real `[ssl]` section.

- `[server] max_connections` and `[server] keepalive_timeout` are now enforced. Both keys have been parsed, validated, printed by `veloserve config show` and documented since the config module was written, but no code ever read them: the accept loops spawned an unbounded task per socket and built each connection with no timer, so hyper had no way to apply a header read timeout. A client could open sockets and dribble one header byte at a time until the process ran out of file descriptors and tasks — on shared hosting, one tenant's attacker taking down every tenant. Connections are now capped by a semaphore shared across the HTTP and HTTPS listeners, and a connection that holds a slot without a request in flight is closed after `keepalive_timeout`.
- The TLS accept loop performed its handshake inside the spawned task with no bound, so a client could hold a connection slot open by starting a handshake and stalling. The handshake is now subject to the same `keepalive_timeout`.

### PHP socket mode (vephp)

- **`[php] mode = "socket"` now actually uses vephp** (#73). Previously it only
  checked that the socket file existed and then ran php-cgi itself as the
  VeloServe user, so none of vephp's isolation applied: not the `--docroot`
  sandbox, not the per-user worker. VeloServe now sends each PHP request
  (CGI environment and body) to vephp over the framed protocol and parses
  php-cgi's output exactly as in CGI mode. If vephp is down the request fails
  with a 500; there is no fallback to running PHP in-process.
- vephp fixes found along the way:
  - Every PHP request was serialized: the pool lock was held for the whole
    php-cgi run. Requests now run concurrently up to `--workers`.
  - POST bodies never reached PHP: php-cgi was started with an empty stdin.
  - A full pool returned `202` with an empty body and the request was never
    run. Requests now wait up to 10 seconds for a free worker, then get a 503.
  - When PHP exited non-zero, its output was discarded; it is now returned,
    matching CGI mode (a PHP fatal error page reaches the browser).
- The vephp wire protocol moved into the library (`veloserve::vephp_protocol`)
  so VeloServe and vephp share one definition.

---

- `[server] request_timeout` is now enforced. The key has been parsed, defaulted to 60, printed by `veloserve config show` and documented since the config module was written, but nothing ever read it, so a request had no upper bound on how long it could run. The clearest way to reach that: `RequestHandler::handle` collects the whole request body before routing, so a client that sends a `Content-Length` and then stops sending pins a connection and its task indefinitely — no PHP and no large file needed, just an unfinished upload. Request handling is now bounded, and a request that exceeds the limit is answered with 504 Gateway Timeout.

### Notes for operators

- The default is unchanged (`request_timeout = 60`), so a server already serving requests inside its documented limit behaves as before — it is now held to it. Set `request_timeout = 0` to restore the previous unbounded behaviour.
- The bound covers the request body read, cache lookups, filesystem work and PHP execution. It sits above `[php] max_execution_time`, which continues to bound PHP on its own; whichever is smaller is what a slow PHP request hits first.
- Work already handed to a blocking task or a PHP child process is not cancelled by the timeout — the client gets its 504 and stops waiting, but a PHP request keeps running until `max_execution_time` retires it.

### Fixed

- `[[virtualhost]] error_pages` is now implemented. The key has been documented in `docs/configuration.md` since the config module was written, but nothing outside the config struct ever read it, so a configured 404 or 500 page was silently ignored and every site got the built-in VeloServe body.
- The documented form, `error_pages = { 404 = "/404.html" }`, could not even be loaded: TOML table keys are strings, so they never deserialized into the `HashMap<u16, String>` the struct declared, and the server exited at startup with `invalid type: string "404", expected u16`. Status-code keys are now parsed, and a key that is not a 4xx or 5xx code is rejected with a message naming it instead of being dropped.

### Notes for operators

- Paths are relative to the virtual host's document root; `..` cannot escape it.
- Only errors VeloServe generates itself are replaced. A 404 or 500 that came back from a PHP application keeps the application's own response, the way nginx leaves upstream errors alone unless told to intercept them.
- PHP error pages are not supported — a `.php` page is refused rather than served as source. A page that is missing, is not a regular file, or is larger than 1 MiB is logged and falls back to the built-in body, so a mistyped path cannot turn one error into a worse one.
- The `Content-Type` follows the error page's own extension. The status code is unchanged.

---

## 1.0.7 - 2026-12-19

Security fixes only. **Everyone should upgrade:** all earlier releases let anyone
read files outside the website's folder and use the control API without a token.

**Before you upgrade**

- The control API and the WordPress plugin need a token now. Set `[api] tokens` or
  `VELOSERVE_API_TOKEN`, and the same token in the plugin. Websites themselves keep
  working without it.
- If you run `vephp`, start it with `--docroot` and add the user VeloServe runs as
  to the group of the socket.

**After you upgrade**

- Treat passwords and keys in files the server could read as known to others, above
  all `.env`, `.git` and `wp-config.php`, and change them.

### Security

- Fixed a path traversal that let any unauthenticated request read **and execute** files outside the virtual host's document root. `resolve_path` stripped the leading `/` before percent-decoding, so an encoded separator (`/%2Fetc%2Fpasswd`) decoded into a root component afterwards and `Path::join` discarded the document root entirely. On shared hosting that meant reading — and, for a `.php` target, running — another tenant's files. Request paths are now decoded first and reduced to their normal components only, and the resolved path is checked against the canonicalized document root before anything is served or executed.
- As part of that check, a symlink under the document root that points outside it is no longer followed; such a request now returns 403 instead of serving the target.
- The same check now covers directory index files and the front-controller `index.php`, so a symlinked `index.html` inside a directory under the root can no longer point at another tenant's file.

- **Hidden files are no longer served.** Anyone could download `.env`,
  `.git/config`, `.htaccess` and other files starting with a dot from a document
  root. VeloServe now treats them, and everything in hidden folders, as not
  found. `/.well-known/` stays available. **If such a file was in a document root
  before, treat its passwords and keys as known to others and change them.**
- **PHP source code is no longer sent to visitors.** `.phtml` files are now run as
  PHP, as Apache does. Files ending in `.phps` or in an old version number, such
  as `.php5`, are refused.
- Pages cached on disk or in Redis by an earlier release are ignored, because they
  can contain pages from outside a document root.
- The TLS library is updated; the old version had known vulnerabilities.

### VeloServe server

- **Security: the `/api/v1/*` control API now requires a bearer token.** It was
  routed on path prefix alone and dispatched all eight of its routes without
  checking any credential, on the same public listener that serves customer
  sites. A bare `GET https://any-site/api/v1/cache/purge` from anywhere on the
  internet dropped the entire shared cache for every tenant on the box; `warm`
  let an anonymous caller queue arbitrary crawls, `wordpress/register` let anyone
  register a site, and `status` / `cache/config` handed out the server
  configuration (including `redis_url`) to whoever asked.
- Tokens are read from `[api] tokens` — the block the WHM plugin has been writing
  since 1.0.6 and the server never read — so tokens already issued in *WHM →
  VeloServe → Settings* start working with no migration. `VELOSERVE_API_TOKEN` is
  accepted alongside that list for standalone deployments that would rather not
  put the secret in a config file. Presented tokens are compared in constant time
  against every configured token.
- **Breaking for unconfigured servers, deliberately:** with no token configured
  anywhere the control API refuses every request with `503` rather than serving
  it anonymously, and logs a warning at startup. A request with a missing or
  wrong token gets `401` with `WWW-Authenticate: Bearer`. `/health`, `/healthz`
  and all site content are unaffected.
- The WordPress plugin already sent `Authorization: Bearer <api_token>`, so
  filling in its existing **API Token** setting is all that is needed on that
  side. `veloserve cache warm` gained `--api-token` and falls back to
  `VELOSERVE_API_TOKEN`.

### vephp worker (security)

The `vephp` Unix socket was an unauthenticated "execute this file" service reachable by every local user. On the shared-hosting and cPanel deployments it targets, every tenant is a local user, so this was a cross-tenant privilege escalation. Anyone running `vephp` should upgrade.

- Socket is now created mode **0660** instead of 0666, so only the owner and the socket's group can connect. **Operators must add the user VeloServe runs as to that group.**
- Added `--docroot <PATH>` (repeatable). `script_path` from a request is now canonicalized and must resolve to a regular `.php` file inside a configured document root; `..` traversal and symlinks pointing out of a root are refused. With no `--docroot` set, `vephp` starts, warns, and refuses every Execute request rather than running whatever path a caller names.
- Request environment is now allowlisted to CGI/1.1 variables plus `HTTP_*`. Previously every caller-supplied `server_vars` entry was passed through, so `LD_PRELOAD`, `PHPRC` or `PHP_INI_SCAN_DIR` could run the caller's code as the `vephp` user. `HTTP_PROXY` is dropped as well (httpoxy, CVE-2016-5385).
- Both directions of the socket protocol are now length-prefixed frames (4-byte big-endian length, 8 MiB cap). The previous single 64 KiB read truncated any larger request into a deserialization error and could accept a short read as a complete message.
- Connections now carry a 30-second read/write timeout, so a caller cannot hold serving threads open indefinitely.
- php-cgi runs the file named by `SCRIPT_FILENAME` in CGI mode, not its argv path, so vephp now sets `SCRIPT_FILENAME` to the validated script itself; a caller-supplied value can no longer redirect execution outside the document roots.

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

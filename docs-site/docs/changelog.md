# Changelog

The main changes of each release. The full list, with technical details, is in
[CHANGELOG.md](https://github.com/veloserve/veloserve/blob/main/CHANGELOG.md), and the
downloads are on [GitHub Releases](https://github.com/veloserve/veloserve/releases).

## 1.0.7 (19 December 2026)

!!! danger "Security release: everyone should upgrade"
    All earlier versions let anyone read files outside the website's folder and use
    the control API without a token.

### Before you upgrade

- **Set an API token.** The control API and the WordPress plugin need one now. Put it in
  `[api] tokens` or `VELOSERVE_API_TOKEN`, and the same token in the plugin. On cPanel,
  create it in *WHM → VeloServe → Settings → API Tokens*. Websites keep working without
  it.
- **If you run `vephp`,** start it with `--docroot <folder>` and add the user VeloServe
  runs as to the group of the socket. Without `--docroot` it runs no scripts.

### After you upgrade

- **Change passwords and keys** in files the server could read, above all `.env`, `.git`
  and `wp-config.php`. Treat them as known to others.

### Security fixes

- Files outside the document root are refused, also through encoded paths and symbolic
  links.
- Hidden files such as `.env` and `.git/config` are not served. `/.well-known/` still is.
- PHP source is not sent. `.phtml` files run as PHP; `.phps` and old endings such as
  `.php5` are refused.
- The control API under `/api/v1/` needs a token.
- `vephp` runs only scripts in the folders you allow, and not every local user can
  connect to it.
- The TLS and cache libraries are updated, because the old versions had known
  vulnerabilities.
- Pages cached on disk or in Redis by earlier versions are ignored.

### Known problems

These are not new in 1.0.7. All are fixed in the code for 1.1.0.

- Images, archives and other binary files that PHP sends arrive empty or damaged in CGI
  and socket mode, and most headers that PHP sets are dropped.
- The limits for connections, request time and body size have no effect. Set them in a
  proxy in front.
- `SIGHUP` stops the server instead of reloading the configuration. Restart it instead.
- `veloserve cache purge` reports success but purges nothing. Use the
  [API](configuration/cache.md#cache-management-api).
- `[virtualhost.cache] vary` and `[ssl] protocols` are ignored, and `error_pages` keeps
  the server from starting.

## 1.0.6 (8 March 2026)

- The WHM plugin appears in the WHM menu and can create API tokens.
- The WordPress plugin can register a site, and finds the server on port 80.

Earlier versions are in [CHANGELOG.md](https://github.com/veloserve/veloserve/blob/main/CHANGELOG.md).

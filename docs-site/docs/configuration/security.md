# Security

VeloServe has no `[security]` section. What it does without configuration, and
what you have to add elsewhere, is listed here.

## Always on

- **Files outside the document root are refused**, also through `..`, encoded
  paths or symbolic links.
- **Hidden files are not served.** Anything starting with a dot, such as `.env`,
  `.git/` and `.htaccess`, is answered as not found. `/.well-known/` is the
  exception.
- **Folders are not listed.** A folder without an index file gets `403`.
- **The control API needs a token.** Without one it refuses every request. See
  [Cache](cache.md).
- **Static files are sent with `X-Content-Type-Options: nosniff`.**

Backup copies such as `wp-config.php.bak` or `database.sql` are ordinary files and
are served. Do not keep them in a document root.

## Limits

```toml
[server]
max_connections = 10000
keepalive_timeout = 75
request_timeout = 60
max_body_size = "100M"
```

These apply to the server as a whole, not to each visitor.

## Not included

| Not in VeloServe | Where to do it |
|------------------|----------------|
| Custom response headers, such as `X-Frame-Options` | In PHP with `header()`, a WordPress plugin, or a proxy in front |
| Rate limiting per IP address | A proxy or CDN in front, or a firewall |
| Blocking requests by pattern (WAF) | A proxy or CDN in front, or a WordPress security plugin |

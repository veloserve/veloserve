# Security

VeloServe has no `[security]` section. What it does without configuration, and
what you have to add elsewhere, is listed here.

## Always on

- **Files outside the document root are refused**, also through `..`, encoded
  paths or symbolic links.
- **Hidden files are not served.** Anything starting with a dot, such as `.env`,
  `.git/` and `.htaccess`, is answered as not found. `/.well-known/` is the
  exception.
- **PHP source is not sent.** `.php` and `.phtml` files run as PHP. `.phps` and old
  endings such as `.php5` are refused.
- **Folders are not listed.** A folder without an index file gets `403`.
- **The control API needs a token.** Without one it refuses every request. See
  [Cache](cache.md).
- **Static files are sent with `X-Content-Type-Options: nosniff`.**

Backup copies such as `wp-config.php.bak` or `database.sql` are ordinary files and
are served. Do not keep them in a document root.

!!! danger "Upgrade to 1.0.7"
    Up to 1.0.6, anyone could read hidden files and files outside the document root,
    and use the control API without a token. After the upgrade, change the passwords
    and keys in files the server could read, such as `.env` and `wp-config.php`. See
    the [changelog](../changelog.md).

## Limits

Version 1.0.7 does not limit connections, request time or body size, although the
settings exist. On a public server, set these limits in a proxy or CDN in front. They
take effect from 1.1.0.

## Not included

| Not in VeloServe | Where to do it |
|------------------|----------------|
| Custom response headers, such as `X-Frame-Options` | In PHP with `header()`, a WordPress plugin, or a proxy in front |
| Rate limiting per IP address | A proxy or CDN in front, or a firewall |
| Blocking requests by pattern (WAF) | A proxy or CDN in front, or a WordPress security plugin |

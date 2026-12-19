# Virtual Hosts

Virtual hosts allow VeloServe to serve multiple websites from a single server, each with its own domain, document root, and settings.

## Basic Virtual Host

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
```

## Catch-All

Use `*` as the domain to match all requests that don't match a specific virtual host:

```toml
[[virtualhost]]
domain = "*"
root = "/var/www/default"
```

## Full Options

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
index = ["index.php", "index.html", "index.htm"]
platform = "wordpress"
ssl_certificate = "/path/to/cert.pem"
ssl_certificate_key = "/path/to/key.pem"

[virtualhost.cache]
enable = true
ttl = 3600
exclude = ["/wp-admin/*", "/wp-login.php", "/cart/*"]
```

## Options Reference

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `domain` | string | required | Domain name (`*` for catch-all) |
| `root` | string | required | Document root path |
| `index` | array | `["index.php", "index.html"]` | Index file names in priority order |
| `platform` | string | none | `wordpress` or `magento2`: which usual pages `veloserve cache warm --deterministic` visits |
| `ssl_certificate` | string | none | Path to SSL certificate for this domain |
| `ssl_certificate_key` | string | none | Path to SSL private key for this domain |

## Per-Vhost Cache

```toml
[virtualhost.cache]
enable = true
ttl = 3600
exclude = ["/wp-admin/*", "/wp-login.php"]
```

Requests with a login, session or WooCommerce cookie are never cached. From
1.1.0, `vary` keeps a separate copy for each value of the request headers it names;
1.0.7 ignores it.

## Several Names for One Site

Each name needs its own entry. They can share a document root:

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"

[[virtualhost]]
domain = "www.example.com"
root = "/var/www/example.com"
```

## Multiple Virtual Hosts

```toml
[[virtualhost]]
domain = "blog.example.com"
root = "/var/www/blog"
platform = "wordpress"

[[virtualhost]]
domain = "shop.example.com"
root = "/var/www/shop"
platform = "magento2"

[[virtualhost]]
domain = "*"
root = "/var/www/default"
```

VeloServe matches requests in the order virtual hosts are defined. The first match wins. Place the catch-all (`*`) last.

# WordPress Guide

This guide covers running WordPress on VeloServe with optimal performance settings.

For plugin setup, control-plane connection, CDN purge cascading, and operator workflows, see the dedicated [WordPress Plugin guide](wordpress-plugin.md).

## Requirements

- VeloServe installed ([Installation Guide](../getting-started/installation.md))
- PHP 8.0+ with required extensions
- MySQL or MariaDB

### PHP Extensions

```bash
# Ubuntu / Debian
sudo apt install php-cgi php-mysql php-curl php-gd php-mbstring \
    php-xml php-zip php-intl php-imagick php-opcache

# AlmaLinux / Rocky
sudo dnf install php-cgi php-mysqlnd php-curl php-gd php-mbstring \
    php-xml php-zip php-intl php-pecl-imagick php-opcache
```

## Configuration

```toml
[server]
listen = "0.0.0.0:80"
workers = "auto"

[php]
enable = true
mode = "cgi"
binary_path = "/usr/bin/php-cgi"
workers = 8
memory_limit = "256M"
max_execution_time = 300
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=128",
    "opcache.max_accelerated_files=10000",
    "upload_max_filesize=64M",
    "post_max_size=64M"
]

[cache]
enable = true
storage = "memory"
memory_limit = "512M"
default_ttl = 3600

[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
platform = "wordpress"

[virtualhost.cache]
enable = true
ttl = 3600
exclude = [
    "/wp-admin/*",
    "/wp-login.php",
    "/wp-cron.php",
    "/xmlrpc.php",
    "/wp-json/*",
    "/cart/*",
    "/checkout/*",
    "/my-account/*"
]
```

## WordPress-Specific Settings

### What Works by Itself

- Requests with a `wordpress_logged_in_*`, session or WooCommerce cookie are never
  cached.
- Addresses without a matching file go to `index.php`, so permalinks work.

Exclude the admin pages, cart and checkout from the cache yourself, as in the
example above. `platform = "wordpress"` only tells
`veloserve cache warm --deterministic` which usual pages to visit.

### WooCommerce

For WooCommerce sites, increase PHP limits:

```toml
[php]
memory_limit = "512M"
max_execution_time = 600
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=256",
    "upload_max_filesize=128M",
    "post_max_size=128M",
    "max_input_vars=5000"
]
```

### Multisite

For WordPress Multisite, add one entry for each domain, with the same root:

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
platform = "wordpress"

[[virtualhost]]
domain = "site2.example.com"
root = "/var/www/example.com"
platform = "wordpress"
```

## Performance Tips

1. **Enable the built-in cache** — cached pages do not start PHP
2. **Use a Redis object cache** plugin alongside VeloServe's page cache
3. **Set enough PHP `workers`** for the uncached pages

## Troubleshooting

### Permalinks not working

VeloServe handles clean URLs automatically. If permalinks don't work, verify the `.htaccess` file is not required (VeloServe does not read `.htaccess`).

### White screen of death

1. Enable error display temporarily: `display_errors = true`
2. Check PHP error log: `tail -f /var/log/veloserve/php_errors.log`
3. Increase `memory_limit` if seeing "Allowed memory size exhausted"

### Plugin or theme errors

Some plugins expect Apache-specific features. Check:

- `mod_rewrite` rules — VeloServe handles URL routing natively
- `.htaccess` directives — not supported; move rules to VeloServe config

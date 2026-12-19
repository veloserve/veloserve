# SAPI Mode (Embedded PHP)

In SAPI mode PHP runs inside the VeloServe process, through FFI (Foreign Function
Interface), instead of in a new `php-cgi` process for each request.

!!! warning "One PHP request at a time"
    All PHP code runs on a single thread. A slow script makes every other PHP
    request wait. Cached pages and static files are not affected.

## How It Works

```
HTTP Request → VeloServe → FFI call to libphp → Execute Script → HTTP Response
                  ↑
             in-process
```

PHP is initialized once at server startup. For each request:

1. Superglobals are set up (`$_SERVER`, `$_GET`, `$_POST`, `$_FILES`, `$_COOKIE`)
2. `php_execute_script()` is called via FFI
3. The output buffer is captured
4. The response is returned to the client


## Compared with CGI Mode

| Metric | CGI Mode | SAPI Mode |
|--------|----------|-----------|
| PHP requests at the same time | `workers` | 1 |
| PHP crash | Ends one request | Ends the server |
| Process model | Fork per request | In-process |
| Setup complexity | Easy | Requires libphp-embed |

## Prerequisites

You need the PHP embed SAPI library (`libphp-embed`) installed on your system.

=== "Ubuntu / Debian"

    ```bash
    sudo apt install php-dev libphp-embed libxml2-dev libsodium-dev libargon2-dev
    ```

=== "Fedora / RHEL / AlmaLinux"

    ```bash
    sudo dnf install php-devel php-embedded libxml2-devel libsodium-devel
    ```

=== "From Source"

    If your distribution does not package the embed SAPI, compile PHP from source:

    ```bash
    wget https://www.php.net/distributions/php-8.3.x.tar.gz
    tar -xzf php-8.3.x.tar.gz && cd php-8.3.x

    ./configure \
        --enable-embed \
        --with-openssl \
        --with-curl \
        --with-gd \
        --with-mysqli \
        --with-pdo-mysql \
        --enable-mbstring \
        --enable-intl \
        --enable-opcache

    make -j$(nproc)
    sudo make install
    ```

## Building VeloServe with SAPI

```bash
git clone https://github.com/veloserve/veloserve.git
cd veloserve
cargo build --release --features php-embed
```

!!! warning "Build requirement"
    The `php-embed` feature requires `libphp` to be discoverable by `pkg-config` or present in standard library paths. If the build fails, ensure `php-config --includes` returns valid paths.

## Configuration

Set `mode = "embed"`. Without it, this build uses `php-cgi` as well:

```toml
[server]
listen = "0.0.0.0:8080"

[php]
enable = true
mode = "embed"
memory_limit = "256M"

[[virtualhost]]
domain = "*"
root = "/var/www/html"
```

### SAPI-Specific Settings

| Setting | Description | Default |
|---------|-------------|---------|
| `embed_stack_limit` | Stack size for PHP execution threads | `512M` |

```toml
[php]
enable = true
mode = "embed"
embed_stack_limit = "512M"
```

### OPcache Integration

OPcache keeps compiled scripts in memory between requests:

```toml
[php]
ini_settings = [
    "opcache.enable=1",
    "opcache.memory_consumption=256",
    "opcache.max_accelerated_files=20000",
    "opcache.validate_timestamps=0",
    "opcache.revalidate_freq=0",
    "opcache.interned_strings_buffer=16",
    "opcache.fast_shutdown=1"
]
```

!!! note
    Set `opcache.validate_timestamps=1` during development so file changes are picked up automatically.

## Session Support

SAPI mode fully supports PHP sessions. Sessions are handled via the standard PHP session mechanism (`session_start()`, `$_SESSION`, etc.) — VeloServe does not interfere with session storage.

For file-based sessions, ensure the session save path is writable:

```bash
sudo mkdir -p /var/lib/php/sessions
sudo chown www-data:www-data /var/lib/php/sessions
```

## Error Logging

```toml
[php]
error_log = "/var/log/veloserve/php_errors.log"
display_errors = false
```

Make sure the log directory exists:

```bash
sudo mkdir -p /var/log/veloserve
sudo chown $USER:$USER /var/log/veloserve
```

## Troubleshooting

### Build fails: "cannot find libphp"

Ensure the PHP embed library is installed and discoverable:

```bash
# Check if php-config is available
php-config --includes
php-config --libs

# Check for libphp
find /usr -name "libphp*" 2>/dev/null
```

### Stack overflow with complex scripts

Increase the embed stack limit:

```toml
[php]
embed_stack_limit = "1G"
```

### Extensions not loading

Ensure extensions are installed for the same PHP version used by the embed SAPI:

```bash
php -m        # System PHP modules
php -i | grep "Loaded Configuration File"
```

## Next Steps

- **[CGI Mode](cgi-mode.md)** — simpler alternative for development
- **[PHP Configuration](../configuration/php.md)** — full PHP config reference
- **[Performance Tuning](../guides/performance.md)** — optimize for production
- **[WordPress Guide](../guides/wordpress.md)** — WordPress-specific setup

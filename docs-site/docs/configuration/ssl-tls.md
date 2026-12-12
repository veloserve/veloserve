# SSL / TLS Configuration

VeloServe supports HTTPS via `rustls`, a pure-Rust TLS implementation, with HTTP/2 and SNI.

## Enabling HTTPS

```toml
[server]
listen = "0.0.0.0:80"
listen_ssl = "0.0.0.0:443"

[ssl]
cert = "/etc/veloserve/ssl/cert.pem"
key = "/etc/veloserve/ssl/key.pem"
```

:::warning

Earlier versions of this page documented a `[tls]` section. It does not exist,
and the server ignores unknown sections without a warning, so a config copied
from it served no TLS. Use `[server] listen_ssl` with `[ssl]` as shown above.

:::

## HTTP/2

HTTP/2 is negotiated over TLS via ALPN and requires no configuration. The HTTPS
listener advertises `h2` and `http/1.1`, in that order, on every connection:

- A client that asks for `h2` is served HTTP/2.
- A client that asks for `http/1.1`, or sends no ALPN extension at all, is
  served HTTP/1.1.

There is no key to turn ALPN off or to reorder the list. HTTP/2 is only offered
on the HTTPS listener — the plaintext `listen` port is always HTTP/1.1, as
VeloServe does not implement h2c (cleartext HTTP/2) or HTTP/3.

An HTTP/2 connection with no open request is closed after `[server]
keepalive_timeout` seconds. Each connection can carry up to 200 requests at once,
and counts once towards `max_connections`.

## Global SSL (Fallback Certificate)

The `[ssl]` section provides a fallback certificate for requests that don't match any per-vhost certificate:

```toml
[ssl]
cert = "/etc/veloserve/ssl/server.crt"
key = "/etc/veloserve/ssl/server.key"
```

## Per-Domain SSL (SNI)

Each virtual host can specify its own certificate for SNI-based resolution:

```toml
[[virtualhost]]
domain = "example.com"
root = "/var/www/example.com"
ssl_certificate = "/etc/ssl/certs/example.com.crt"
ssl_certificate_key = "/etc/ssl/private/example.com.key"

[[virtualhost]]
domain = "shop.example.com"
root = "/var/www/shop"
ssl_certificate = "/etc/ssl/certs/shop.example.com.crt"
ssl_certificate_key = "/etc/ssl/private/shop.example.com.key"
```

When a TLS client connects with SNI, VeloServe looks up the matching virtualhost's certificate. If no match is found, the global `[ssl]` certificate is used.

## Let's Encrypt / ACME

VeloServe works with any ACME client. For example, with `certbot`:

```bash
certbot certonly --webroot -w /var/www/example.com -d example.com
```

Then configure:

```toml
[[virtualhost]]
domain = "example.com"
ssl_certificate = "/etc/letsencrypt/live/example.com/fullchain.pem"
ssl_certificate_key = "/etc/letsencrypt/live/example.com/privkey.pem"
```

Reload VeloServe after certificate renewal:

```bash
systemctl reload veloserve
```

## Self-Signed Certificates

For development or testing:

```bash
openssl req -x509 -newkey rsa:4096 -keyout key.pem -out cert.pem -days 365 -nodes \
  -subj "/CN=localhost"
```

```toml
[ssl]
cert = "./cert.pem"
key = "./key.pem"
```

# VeloPanel Installation

## Requirements

- **OS**: Linux (x86_64 or aarch64) — Ubuntu 22.04+, Debian 12+, AlmaLinux 9+, Rocky 9+
- **Database**: MariaDB 10.5+, MySQL 8+ or PostgreSQL 13+; the installer sets one up if needed
- **Privileges**: Root access

## Install with one command

On a fresh server, as root:

```bash
curl -sSL https://veloserve.io/install.sh | bash -s -- --with-panel
```

The installer asks for the database, the panel port and an admin account, installs VeloServe and
VeloPanel, and starts both. The panel is then at `https://your-server:7070`. Without `--with-panel`
the same command asks whether to install VeloServe alone or with VeloPanel.

!!! note "License"
    VeloServe is open source (MIT). VeloPanel is proprietary: the Community plan is free for
    1 account and 1 domain, and Pro and Business need a [license key](https://veloserve.io/pricing).
    The installer shows the terms and asks you to accept them.

!!! warning "VeloPanel manages the VeloServe configuration"
    If VeloServe is already installed, its `veloserve.toml` is kept as a backup and replaced.

### Without questions

```bash
export VELOPANEL_ADMIN_PASSWORD='at-least-8-characters'
curl -sSL https://veloserve.io/install.sh | bash -s -- --with-panel --unattended --accept-license
```

| Variable | Default | Meaning |
|----------|---------|---------|
| `VELOPANEL_ADMIN_PASSWORD` | required | Admin password |
| `VELOPANEL_ADMIN_USER` | `admin` | Admin username |
| `VELOPANEL_DB` | `mariadb` | `mariadb`, `mysql` or `postgresql` |
| `VELOPANEL_PORT` | `7070` | Panel port |
| `VELOPANEL_LICENSE_KEY` | empty | Pro or Business key |
| `VELOPANEL_HOSTNAME` | empty | Name of the panel, such as `panel.example.com`. It must point to this server; the panel then gets a Let's Encrypt certificate for it |

## Install by hand

### 1. Install VeloServe and the VeloPanel binary

[Install VeloServe](../getting-started/installation.md) first. Then download the VeloPanel binary
from the newest `panel-v...` release on
[GitHub](https://github.com/veloserve/veloserve/releases), [check its
signature](../getting-started/installation.md#check-the-signature), and copy it into place:

```bash
install -m 755 velopanel-vX.Y.Z-linux-x86_64 /usr/local/bin/velopanel   # or linux-aarch64
```

### 2. Create directories

```bash
mkdir -p /etc/veloserve/ssl /etc/veloserve/vhosts /var/lib/velopanel/backups /var/log/veloserve
```

### 3. Set up the database

=== "MySQL / MariaDB"

    ```bash
    mysql -u root <<SQL
    CREATE DATABASE velopanel CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
    CREATE USER 'velopanel'@'localhost' IDENTIFIED BY 'your-strong-password';
    GRANT ALL PRIVILEGES ON velopanel.* TO 'velopanel'@'localhost';
    FLUSH PRIVILEGES;
    SQL
    ```

=== "PostgreSQL"

    ```bash
    sudo -u postgres psql <<SQL
    CREATE USER velopanel WITH PASSWORD 'your-strong-password';
    CREATE DATABASE velopanel OWNER velopanel;
    SQL
    ```

=== "SQLite"

    No setup needed — the database file is created automatically.

### 4. Create the config

```bash
cat > /etc/veloserve/velopanel.toml <<'TOML'
bind_address = "0.0.0.0"
bind_port = 7070

# Choose your database backend:
# MySQL:      mysql://velopanel:password@localhost/velopanel
# PostgreSQL: postgres://velopanel:password@localhost/velopanel
# SQLite:     sqlite:///var/lib/velopanel/velopanel.db?mode=rwc
database_url = "mysql://velopanel:your-strong-password@localhost/velopanel"

# ACME / Let's Encrypt (set your email to enable SSL provisioning)
acme_email = "admin@yourdomain.com"
acme_staging = false

# Auto-generated if left empty
jwt_secret = ""

home_base = "/home"
veloserve_config_path = "/etc/veloserve/veloserve.toml"

# Community tier limits (override with a license key)
max_accounts_free = 1
max_domains_free = 1
TOML
```

### 5. Install the systemd service

```bash
cat > /etc/systemd/system/velopanel.service <<'EOF'
[Unit]
Description=VeloPanel - Web Hosting Control Panel
After=network.target mysql.service veloserve.service
Wants=network.target veloserve.service

[Service]
Type=simple
ExecStart=/usr/local/bin/velopanel
Restart=always
RestartSec=5
User=root
Group=root
Environment=VELOPANEL_CONFIG=/etc/veloserve/velopanel.toml
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now velopanel
```

### 6. Verify

```bash
systemctl status velopanel
curl -s http://localhost:7070/api/auth/setup \
  -H "Content-Type: application/json" \
  -d '{"username":"admin","password":"YourSecurePassword"}'
```

## Configuration Reference

| Key | Default | Description |
|---|---|---|
| `bind_address` | `0.0.0.0` | Listen address |
| `bind_port` | `7070` | Listen port |
| `database_url` | `mysql://velopanel:velopanel@localhost/velopanel` | Database connection URL |
| `jwt_secret` | (auto-generated) | Secret for JWT signing |
| `server_hostname` | (auto-detected) | Server hostname |
| `home_base` | `/home` | Base directory for account home dirs |
| `veloserve_config_path` | `/etc/veloserve/veloserve.toml` | Path to VeloServe config |
| `acme_email` | (empty) | Address Let's Encrypt may contact; optional |
| `acme_staging` | `false` | Use Let's Encrypt staging environment |
| `max_accounts_free` | `1` | Max accounts on community tier |
| `max_domains_free` | `1` | Max domains on community tier |
| `license_key_path` | (empty) | Path to license key file for Pro/Business |

## Uninstall

This removes the service and the binary. Your configuration in `/etc/veloserve`, the panel data in
`/var/lib/velopanel` and the hosted sites are kept.

```bash
systemctl disable --now velopanel
rm /etc/systemd/system/velopanel.service /usr/local/bin/velopanel
systemctl daemon-reload
```

# Installation

## Quick Install (Recommended)

```bash
curl -sSL https://veloserve.io/install.sh | bash
```

On Linux the installer asks whether to install VeloServe alone or together with
[VeloPanel](../velopanel/installation.md), the hosting control panel.

## Manual Download

Download pre-built binaries from [GitHub Releases](https://github.com/veloserve/veloserve/releases):

| Platform | Architecture | Download |
|----------|-------------|----------|
| Linux | x86_64 (glibc 2.34+: AlmaLinux 9, Debian 12, Ubuntu 22.04 or newer) | `veloserve-vX.X.X-x86_64-unknown-linux-gnu.tar.gz` |
| Linux | x86_64 with embedded PHP (Ubuntu 24.04) | `veloserve-vX.X.X-x86_64-unknown-linux-gnu-php-embed.tar.gz` |
| Linux | ARM64 | `veloserve-vX.X.X-aarch64-unknown-linux-gnu.tar.gz` |
| macOS | Intel (x86_64) | `veloserve-vX.X.X-x86_64-apple-darwin.tar.gz` |
| macOS | Apple Silicon | `veloserve-vX.X.X-aarch64-apple-darwin.tar.gz` |
| Windows | x86_64 | `veloserve-vX.X.X-x86_64-pc-windows-msvc.zip` |

### Linux / macOS

```bash
# Download (replace version and arch as needed)
curl -LO https://github.com/veloserve/veloserve/releases/download/v1.0.6/veloserve-v1.0.6-x86_64-unknown-linux-gnu.tar.gz

# Extract
tar -xzf veloserve-v1.0.6-x86_64-unknown-linux-gnu.tar.gz

# Install
sudo mv veloserve /usr/local/bin/
sudo chmod +x /usr/local/bin/veloserve

# Verify
veloserve --version
```

### Windows

1. Download the `.zip` file from the releases page
2. Extract to `C:\Program Files\VeloServe\`
3. Add the folder to your PATH, or run directly:

```powershell
.\veloserve.exe --version
```

### Check the signature

Every release contains `SHA256SUMS`, a list of its files, and `SHA256SUMS.sig`, a signature made with
a key that is not stored on GitHub. The installer checks both. For a manual download, put both next to
the downloaded file and run:

```bash
curl -LO https://veloserve.io/release-key.pem
openssl dgst -sha256 -verify release-key.pem -signature SHA256SUMS.sig SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
```

The first check must print `Verified OK` and the second `OK` after the name of your file.

## Build from Source

### Requirements

- Rust 1.70+ — install via [rustup.rs](https://rustup.rs)
- PHP 8.x (for PHP support)

### CGI Mode (Default)

```bash
git clone https://github.com/veloserve/veloserve.git
cd veloserve
cargo build --release
sudo cp target/release/veloserve /usr/local/bin/
```

### SAPI Mode (Embedded PHP)

=== "Ubuntu / Debian"

    ```bash
    sudo apt install php-dev libphp-embed libxml2-dev libsodium-dev libargon2-dev
    ```

=== "Fedora / RHEL / AlmaLinux"

    ```bash
    sudo dnf install php-devel php-embedded libxml2-devel libsodium-devel
    ```

=== "From Source"

    ```bash
    ./configure --enable-embed --with-openssl --with-curl --with-gd
    make && sudo make install
    ```

Then build VeloServe with the embed feature:

```bash
cargo build --release --features php-embed
sudo cp target/release/veloserve /usr/local/bin/
```

## Docker

```dockerfile
FROM rust:latest as builder
WORKDIR /app
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y php-cgi && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/veloserve /usr/local/bin/
EXPOSE 8080
CMD ["veloserve", "--config", "/etc/veloserve/veloserve.toml"]
```

## Verify Installation

```bash
# Check version
veloserve --version

# Check help
veloserve --help

# Test configuration
veloserve config test
```

## Uninstall

```bash
# Remove binary
sudo rm /usr/local/bin/veloserve

# Remove config (optional)
sudo rm -rf /etc/veloserve
```

## Next Steps

- **[Quick Start](quick-start.md)** — get serving in 2 minutes
- **[CGI Mode](../standalone/cgi-mode.md)** — simple, portable PHP execution
- **[SAPI Mode](../standalone/sapi-mode.md)** — maximum performance
- **[cPanel Installation](../cpanel/installation.md)** — deploy on cPanel servers

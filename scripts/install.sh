#!/bin/bash
# VeloServe Installer
# Usage: curl -sSL https://veloserve.io/install.sh | bash
# With the VeloPanel control panel: curl -sSL https://veloserve.io/install.sh | bash -s -- --with-panel
# Or: curl -sSL https://raw.githubusercontent.com/veloserve/veloserve/main/scripts/install.sh | bash

set -e

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# VeloServe version
VERSION="${VELOSERVE_VERSION:-latest}"
INSTALL_DIR="${VELOSERVE_INSTALL_DIR:-/usr/local/bin}"
GITHUB_REPO="veloserve/veloserve"

# ask, yes or no
WITH_PANEL="ask"
PANEL_TAG=""
PANEL_ARGS=()

while [ $# -gt 0 ]; do
    case "$1" in
        --with-panel)    WITH_PANEL="yes" ;;
        --without-panel) WITH_PANEL="no" ;;
        --accept-license|--unattended) PANEL_ARGS+=("$1") ;;
        --help|-h)
            cat << 'EOF'
VeloServe installer

  --with-panel       Also install VeloPanel, the hosting control panel (Linux, as root)
  --without-panel    Install only VeloServe, without asking

With --with-panel:
  --accept-license   Accept the VeloPanel license terms
  --unattended       Ask nothing; needs --accept-license and VELOPANEL_ADMIN_PASSWORD
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $1 (see --help)" >&2
            exit 1
            ;;
    esac
    shift
done
if [ "${#PANEL_ARGS[@]}" -gt 0 ] && [ "${WITH_PANEL}" != "yes" ]; then
    echo "${PANEL_ARGS[*]}: only valid together with --with-panel" >&2
    exit 1
fi

echo -e "${BLUE}"
echo "  ⚡ VeloServe Installer"
echo "  High-performance web server with embedded PHP"
echo -e "${NC}"

# The newest public VeloPanel release, such as "panel-v1.1.0"; empty while there is none.
get_panel_tag() {
    curl -fsSL "https://api.github.com/repos/${GITHUB_REPO}/releases?per_page=100" 2> /dev/null | \
        sed -nE 's/.*"tag_name": *"(panel-v[0-9.]+)".*/\1/p' | head -n 1 || true
}

# Sets PANEL_TAG when VeloPanel should be installed too. Answers come from the terminal, because
# stdin is this script under `curl | bash`. Without a terminal only VeloServe is installed.
choose_components() {
    local tag answer=""

    if [ "${WITH_PANEL}" = "no" ] || [ "$(uname -s)" != "Linux" ]; then
        if [ "${WITH_PANEL}" = "yes" ]; then
            echo -e "${RED}Error: VeloPanel runs on Linux only${NC}"
            exit 1
        fi
        return
    fi

    tag=$(get_panel_tag)
    if [ -z "${tag}" ]; then
        if [ "${WITH_PANEL}" = "yes" ]; then
            echo -e "${RED}Error: no public VeloPanel release found${NC}"
            exit 1
        fi
        return
    fi

    if [ "${WITH_PANEL}" = "ask" ]; then
        { exec 3< /dev/tty; } 2> /dev/null || return 0
        echo "What do you want to install?"
        echo "  1) VeloServe: the web server. Open source (MIT), free for any use. [default]"
        echo "  2) VeloServe + VeloPanel: adds the hosting control panel. Proprietary; free for"
        echo "     1 account and 1 domain, Pro and Business need a license key."
        read -rp "Choose [1-2]: " answer <&3 || answer=""
        exec 3<&-
        case "${answer}" in
            ""|1) return ;;
            2)    ;;
            *)    echo -e "${RED}Error: invalid choice${NC}"; exit 1 ;;
        esac
    fi

    PANEL_TAG="${tag}"
}

# VeloPanel's own installer also installs and configures VeloServe.
install_with_panel() {
    local base="https://github.com/${GITHUB_REPO}/releases/download/${PANEL_TAG}"

    if [ "$(id -u)" -ne 0 ]; then
        echo -e "${RED}Error: VeloPanel must be installed as root. Run: curl -sSL https://veloserve.io/install.sh | sudo bash -s -- --with-panel${NC}"
        exit 1
    fi

    PANEL_TMP=$(mktemp -d)
    trap 'rm -rf "${PANEL_TMP}"' EXIT
    curl -fsSL -o "${PANEL_TMP}/install-panel.sh" "${base}/install-panel.sh"
    curl -fsSL -o "${PANEL_TMP}/install-panel.sh.sha256" "${base}/install-panel.sh.sha256"
    (cd "${PANEL_TMP}" && sha256sum --quiet -c install-panel.sh.sha256)
    bash "${PANEL_TMP}/install-panel.sh" "${PANEL_ARGS[@]}"
}

# Detect OS and architecture
detect_platform() {
    local os arch

    # Detect OS
    case "$(uname -s)" in
        Linux*)     os="linux" ;;
        Darwin*)    os="darwin" ;;
        MINGW*|MSYS*|CYGWIN*) os="windows" ;;
        *)          
            echo -e "${RED}Error: Unsupported operating system$(uname -s)${NC}"
            exit 1
            ;;
    esac

    # Detect architecture
    case "$(uname -m)" in
        x86_64|amd64)   arch="x86_64" ;;
        aarch64|arm64)  arch="aarch64" ;;
        armv7l)         arch="armv7" ;;
        *)
            echo -e "${RED}Error: Unsupported architecture $(uname -m)${NC}"
            exit 1
            ;;
    esac

    echo "${os}-${arch}"
}

# Get the latest release version from GitHub
get_latest_version() {
    curl -sSL "https://api.github.com/repos/${GITHUB_REPO}/releases/latest" | \
        grep '"tag_name":' | sed -E 's/.*"([^"]+)".*/\1/'
}

# Download and install VeloServe
install_veloserve() {
    local platform="$1"
    local version="$2"
    local tmp_dir

    echo -e "${BLUE}→ Detected platform: ${platform}${NC}"
    echo -e "${BLUE}→ Installing version: ${version}${NC}"

    # Create temp directory
    tmp_dir=$(mktemp -d)
    trap "rm -rf ${tmp_dir}" EXIT

    # Release files are named after the Rust target they were built for.
    local target ext="" archive_ext=".tar.gz"
    case "${platform}" in
        linux-x86_64)   target="x86_64-unknown-linux-gnu" ;;
        linux-aarch64)  target="aarch64-unknown-linux-gnu" ;;
        darwin-x86_64)  target="x86_64-apple-darwin" ;;
        darwin-aarch64) target="aarch64-apple-darwin" ;;
        windows-x86_64) target="x86_64-pc-windows-msvc"; ext=".exe"; archive_ext=".zip" ;;
        *)
            echo -e "${YELLOW}⚠ No pre-built binary for ${platform}. Building from source...${NC}"
            install_from_source
            return
            ;;
    esac

    local filename="veloserve-${version}-${target}${archive_ext}"
    local download_url="https://github.com/${GITHUB_REPO}/releases/download/${version}/${filename}"

    echo -e "${BLUE}→ Downloading from: ${download_url}${NC}"

    # Download
    if command -v curl &> /dev/null; then
        curl -fsSL -o "${tmp_dir}/${filename}" "${download_url}" || {
            echo -e "${YELLOW}⚠ Pre-built binary not found. Trying to build from source...${NC}"
            install_from_source
            return
        }
    elif command -v wget &> /dev/null; then
        wget -q -O "${tmp_dir}/${filename}" "${download_url}" || {
            echo -e "${YELLOW}⚠ Pre-built binary not found. Trying to build from source...${NC}"
            install_from_source
            return
        }
    else
        echo -e "${RED}Error: curl or wget is required${NC}"
        exit 1
    fi

    # Extract
    echo -e "${BLUE}→ Extracting...${NC}"
    cd "${tmp_dir}"
    if [ "$archive_ext" = ".zip" ]; then
        unzip -q "${filename}"
    else
        tar -xzf "${filename}"
    fi

    # A system older than the one the binary was built on cannot run it.
    if ! "./veloserve${ext}" --version &> /dev/null; then
        echo -e "${YELLOW}⚠ The pre-built binary does not run on this system. Building from source...${NC}"
        install_from_source
        return
    fi

    # Install binary
    echo -e "${BLUE}→ Installing to ${INSTALL_DIR}...${NC}"
    
    # Check if we need sudo
    if [ -w "${INSTALL_DIR}" ]; then
        mv "veloserve${ext}" "${INSTALL_DIR}/veloserve${ext}"
        chmod +x "${INSTALL_DIR}/veloserve${ext}"
    else
        echo -e "${YELLOW}→ Requesting sudo access to install to ${INSTALL_DIR}${NC}"
        sudo mv "veloserve${ext}" "${INSTALL_DIR}/veloserve${ext}"
        sudo chmod +x "${INSTALL_DIR}/veloserve${ext}"
    fi

    echo -e "${GREEN}✓ VeloServe installed successfully!${NC}"
}

# Fallback: Install from source using cargo
install_from_source() {
    echo -e "${BLUE}→ Installing from source...${NC}"
    
    # Check if cargo is installed
    if ! command -v cargo &> /dev/null; then
        echo -e "${YELLOW}→ Rust not found. Installing Rust...${NC}"
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
        source "$HOME/.cargo/env"
    fi

    # Clone and build
    local tmp_dir=$(mktemp -d)
    trap "rm -rf ${tmp_dir}" EXIT
    
    echo -e "${BLUE}→ Cloning repository...${NC}"
    git clone --depth 1 "https://github.com/${GITHUB_REPO}.git" "${tmp_dir}/veloserve"
    
    echo -e "${BLUE}→ Building (this may take a few minutes)...${NC}"
    cd "${tmp_dir}/veloserve"
    cargo build --release
    
    # Install
    if [ -w "${INSTALL_DIR}" ]; then
        cp "target/release/veloserve" "${INSTALL_DIR}/veloserve"
        chmod +x "${INSTALL_DIR}/veloserve"
    else
        sudo cp "target/release/veloserve" "${INSTALL_DIR}/veloserve"
        sudo chmod +x "${INSTALL_DIR}/veloserve"
    fi
    
    echo -e "${GREEN}✓ VeloServe built and installed successfully!${NC}"
}

# Create default config if it doesn't exist
create_default_config() {
    local config_dir="/etc/veloserve"
    local config_file="${config_dir}/veloserve.toml"
    
    if [ ! -f "${config_file}" ]; then
        echo -e "${BLUE}→ Creating default configuration...${NC}"
        
        if [ -w "/etc" ]; then
            mkdir -p "${config_dir}"
        else
            sudo mkdir -p "${config_dir}"
        fi
        
        cat > /tmp/veloserve.toml << 'EOF'
# VeloServe Configuration
# Documentation: https://veloserve.io/docs

[server]
listen = "0.0.0.0:8080"
workers = "auto"

[php]
enable = true
binary_path = "/usr/bin/php-cgi"
workers = 4
memory_limit = "256M"

[cache]
enable = true
storage = "memory"
default_ttl = 3600

[[virtualhost]]
domain = "*"
root = "/var/www/html"
index = ["index.php", "index.html"]
EOF

        if [ -w "${config_dir}" ]; then
            mv /tmp/veloserve.toml "${config_file}"
        else
            sudo mv /tmp/veloserve.toml "${config_file}"
        fi
    fi
}

# Main installation
main() {
    local platform version

    choose_components
    if [ -n "${PANEL_TAG}" ]; then
        install_with_panel
        return
    fi

    # Detect platform
    platform=$(detect_platform)

    # Get version
    if [ "${VERSION}" = "latest" ]; then
        echo -e "${BLUE}→ Fetching latest version...${NC}"
        version=$(get_latest_version)
        if [ -z "${version}" ]; then
            version="v1.0.6"  # Fallback
        fi
    else
        version="${VERSION}"
    fi

    # Install
    install_veloserve "${platform}" "${version}"
    
    # Create config
    create_default_config

    # Verify installation
    echo ""
    if command -v veloserve &> /dev/null; then
        echo -e "${GREEN}✓ Installation complete!${NC}"
        echo ""
        veloserve --version
        echo ""
        echo -e "${BLUE}Quick Start:${NC}"
        echo "  veloserve --config /etc/veloserve/veloserve.toml"
        echo ""
        echo -e "${BLUE}Or create a simple test:${NC}"
        echo "  mkdir -p /tmp/www && echo '<?php phpinfo();' > /tmp/www/index.php"
        echo "  veloserve start --root /tmp/www --listen 0.0.0.0:8080"
        echo ""
        echo -e "${BLUE}Documentation:${NC} https://veloserve.io"
        echo -e "${BLUE}GitHub:${NC} https://github.com/veloserve/veloserve"
    else
        echo -e "${RED}Installation may have failed. Please check the output above.${NC}"
        exit 1
    fi
}

main "$@"


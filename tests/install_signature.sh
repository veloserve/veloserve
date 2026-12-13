#!/usr/bin/env bash
# install.sh must install a correctly signed release and refuse everything else. Uses a throwaway
# key, and fake `curl` and `sudo` commands, so nothing is downloaded or changed outside a temp folder.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"

case "$(uname -m)" in
    aarch64|arm64) target="aarch64-unknown-linux-gnu" ;;
    *)             target="x86_64-unknown-linux-gnu" ;;
esac

new_key() {
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$work/$1.pem" 2> /dev/null
    openssl pkey -in "$work/$1.pem" -pubout -out "$work/$1.pub.pem"
}
new_key real
new_key attacker

# The installer with the test key in place of the real one.
awk -v body="$(grep -v -- '-----' "$work/real.pub.pem")" '
    /-----BEGIN PUBLIC KEY-----/ { print; print body; skip = 1; next }
    /-----END PUBLIC KEY-----/   { skip = 0 }
    !skip' "$root/scripts/install.sh" > "$work/install.sh"

cat > "$work/bin/curl" << 'EOF'
#!/usr/bin/env bash
while [[ $# -gt 0 ]]; do
    case "$1" in -o) out="$2"; shift ;; https://*) url="$1" ;; esac
    shift
done
case "$url" in
    */releases\?per_page*) echo '  "tag_name": "panel-v8.0.1",' ;;
    */releases/latest)     echo '  "tag_name": "v9.0.1",' ;;
    */releases/download/*) cp "$RELEASES/${url##*/releases/download/}" "$out" 2> /dev/null || exit 22 ;;
    *)                     exit 22 ;;
esac
EOF
printf '#!/bin/sh\nexit 0\n' > "$work/bin/sudo"
printf '#!/bin/sh\necho 0\n' > "$work/bin/id"
# Stands for a source build: no case here may start one.
printf '#!/bin/sh\necho "SOURCE BUILD"\nexit 1\n' > "$work/bin/git"
cp "$work/bin/git" "$work/bin/cargo"
chmod +x "$work/bin/"*

# make_release <version> <what the binary prints>
make_release() {
    local dir="$work/releases/$1"
    mkdir -p "$dir" "$work/build"
    printf '#!/bin/sh\necho "%s"\n' "$2" > "$work/build/veloserve"
    chmod +x "$work/build/veloserve"
    tar -czf "$dir/veloserve-$1-$target.tar.gz" -C "$work/build" veloserve
    sign "$1" real
}
sign() {
    (cd "$work/releases/$1" && sha256sum veloserve-* > SHA256SUMS)
    openssl dgst -sha256 -sign "$work/$2.pem" -out "$work/releases/$1/SHA256SUMS.sig" "$work/releases/$1/SHA256SUMS"
}

make_panel_release() {
    local dir="$work/releases/panel-$1"
    mkdir -p "$dir"
    printf 'printf "#!/bin/sh\\necho panel-%s\\n" > "$VELOSERVE_INSTALL_DIR/veloserve"\nchmod +x "$VELOSERVE_INSTALL_DIR/veloserve"\n' "$1" > "$dir/install-panel.sh"
    echo "binary $1" > "$dir/velopanel-$1-linux-x86_64"
    sign_panel "$1" real
}
sign_panel() {
    local dir="$work/releases/panel-$1"
    (cd "$dir" && sha256sum install-panel.sh velopanel-* > SHA256SUMS)
    openssl dgst -sha256 -sign "$work/$2.pem" -out "$dir/SHA256SUMS.sig" "$dir/SHA256SUMS"
}

releases() {
    rm -rf "$work/releases"
    make_release v9.0.0 old
    make_release v9.0.1 new
    make_panel_release v8.0.0
    make_panel_release v8.0.1
}

failed=0
# check <name> <expected text> <installed binary prints, or "nothing">
check() {
    local out status got="nothing" result=ok
    [[ "$3" != "nothing" ]] || result=failed
    rm -rf "$work/installed"
    mkdir "$work/installed"
    out="$(RELEASES="$work/releases" PATH="$work/installed:$work/bin:$PATH" \
        VELOSERVE_VERSION="${version:-latest}" VELOSERVE_INSTALL_DIR="$work/installed" bash "$work/install.sh" "${option:---without-panel}" 2>&1)" &&
        status=ok || status=failed
    [[ ! -e "$work/installed/veloserve" ]] || got="$("$work/installed/veloserve")"
    if [[ "$got" == "$3" && "$out" == *"$2"* && "$out" != *"SOURCE BUILD"* && "$result" == "$status" ]]; then
        echo "ok    $1"
    else
        printf 'FAIL  %s (installed: %s, run %s)\n%s\n' "$1" "$got" "$status" "$out"
        failed=1
    fi
    releases
}
releases
new="$work/releases/v9.0.1"
archive="veloserve-v9.0.1-$target.tar.gz"
evil() {
    printf '#!/bin/sh\necho evil\n' > "$work/build/veloserve"
    tar -czf "$new/$archive" -C "$work/build" veloserve
}

check "signed release" "Signature checked" new
version=v9.0.0 check "older version asked for by name" "Signature checked" old

evil
check "replaced binary" "not the file that was signed" nothing

evil; (cd "$new" && sha256sum veloserve-* > SHA256SUMS)
check "replaced binary and checksums" "signature of this release is not valid" nothing

evil; sign v9.0.1 attacker
check "signed with another key" "signature of this release is not valid" nothing

rm "$new/SHA256SUMS.sig"
check "signature removed" "has no signature" nothing

rm "$new/SHA256SUMS" "$new/SHA256SUMS.sig"
check "release never signed" "has no signature" nothing

: > "$new/SHA256SUMS.sig"
check "empty signature" "signature of this release is not valid" nothing

cp "$work/releases/v9.0.0/"SHA256SUMS* "$new/"
cp "$work/releases/v9.0.0/veloserve-v9.0.0-$target.tar.gz" "$new/$archive"
check "older release offered as the newest" "not the file that was signed" nothing

rm "$new/$archive"
check "binary removed" "download failed" nothing

version="../evil" check "version that is a path" "not a release version" nothing

option=--with-panel
panel="$work/releases/panel-v8.0.1"
check "VeloPanel: signed release" "Signature checked" panel-v8.0.1

echo 'echo evil' >> "$panel/install-panel.sh"
check "VeloPanel: replaced installer" "not the file that was signed" nothing

echo 'echo evil' >> "$panel/install-panel.sh"; sign_panel v8.0.1 attacker
check "VeloPanel: signed with another key" "signature of this release is not valid" nothing

rm "$panel/SHA256SUMS.sig"
check "VeloPanel: signature removed" "has no signature" nothing

cp "$work/releases/panel-v8.0.0/"{SHA256SUMS*,install-panel.sh} "$panel/"
check "VeloPanel: older release offered as the newest" "another VeloPanel version" nothing

exit "$failed"

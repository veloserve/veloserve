#!/usr/bin/env bash
# Downloads the large files of veloserve.io/demo into website/demo/files. Vercel runs this on every
# deployment of the website; run it yourself to try the demo locally:
#
#   scripts/browser-demo/fetch.sh && python3 -m http.server -d website 8000
#
# Everything is pinned by checksum. VeloServe is the release named in README.md, and its signature is
# checked, so the demo follows each release.
set -euo pipefail

cd "$(dirname "$0")/../.."
out=website/demo/files
UNKERNEL=0.3.0-261211-8c60aa6
# The public release VeloPanel comes from, made with publish-panel.sh. While it does not exist, the demo offers only VeloServe.
PANEL="panel-demo-1"

die() { echo "Error: $*" >&2; exit 1; }
get() { curl -fsSL --retry 3 --max-time 120 -o "$2" "$1" || die "cannot download $1"; }
# npm <package> <file name> <version> <sha512 of the registry, base64>
npm() {
    get "https://registry.npmjs.org/$1/-/$2-$3.tgz" "$work/$2.tgz"
    [[ "$(openssl dgst -sha512 -binary "$work/$2.tgz" | openssl base64 -A)" == "$4" ]] ||
        die "$1 does not match its checksum."
    mkdir -p "$work/$2"
    tar -xzf "$work/$2.tgz" -C "$work/$2" --strip-components=1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
rm -rf "$out"
mkdir -p "$out/_chunks"

npm unkernel unkernel "$UNKERNEL" \
    jT9F0JIsmmdXmi2217tgIWDaE5HtquEUkrlj8mhFLBdKhTqlXebkZUqVgoavG6YUThvKMOQB9dnZreEOrpn+8g==
npm @xterm/xterm xterm 6.0.0 \
    TQwDdQGtwwDt+2cgKDLn0IRaSxYu1tSUjgKarSDkUM0ZNiSRXFpjxEsvc/Zgc5kq5omJ+V0a8/kIM2WD3sMOYg==
npm @xterm/addon-fit addon-fit 0.11.0 \
    jYcgT6xtVYhnhgxh3QgYDnnNMYTcf8ElbxxFzX0IZo+vabQqSPAjC3c1wJrKB5E19VwQei89QCiZZP86DCPF7g==
cp "$work"/unkernel/dist/{web.mjs,unkernel.wasm} "$out/"
cp "$work"/unkernel/dist/_chunks/{core,rolldown-runtime,vk-host,vk-shader}.mjs "$out/_chunks/"
cp "$work"/unkernel/{LICENSE,LICENSE-MIT,THIRD-PARTY.md} "$out/"
# The version is in the name because .js and .css files are cached for a year.
cp "$work/xterm/lib/xterm.js" "$out/xterm-6.0.0.js"
cp "$work/xterm/css/xterm.css" "$out/xterm-6.0.0.css"
cp "$work/addon-fit/lib/addon-fit.js" "$out/addon-fit-0.11.0.js"

get "https://github.com/pithings/unkernel/releases/download/v$UNKERNEL/alpine.erofs" "$out/alpine.erofs"
echo "562fe5903b78ff621cb06ba89c16a07a62eb951fbbad3a2873975a09541c28bc  $out/alpine.erofs" |
    sha256sum -c --quiet || die "alpine.erofs does not match its checksum."

# signed <tag> <file> <name in the demo>: a file of one of our releases
signed() {
    local base="https://github.com/veloserve/veloserve/releases/download/$1" dir="$work/$1" file
    mkdir "$dir"
    for file in SHA256SUMS SHA256SUMS.sig "$2"; do get "$base/$file" "$dir/$file"; done
    openssl dgst -sha256 -verify website/release-key.pem -signature "$dir/SHA256SUMS.sig" \
        "$dir/SHA256SUMS" || die "the signature of $1 is wrong."
    (cd "$dir" && grep -F "  $2" SHA256SUMS | sha256sum -c --quiet) || die "$2 does not match its checksum."
    cp "$dir/$2" "$out/$3"
}

version="$(sed -nE 's/.*badge\/version-([0-9.]+)-.*/\1/p' README.md)"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "no version badge in README.md."
signed "v$version" "veloserve-v$version-aarch64-unknown-linux-gnu.tar.gz" veloserve.tar.gz

# PANEL_FILE is a local file, to test a panel that is not public.
if [[ -n "${PANEL_FILE:-}" ]]; then
    cp "$PANEL_FILE" "$out/velopanel.tar.gz"
else
    status="$(curl -sIL --retry 3 --max-time 30 -o /dev/null -w '%{http_code}' \
        "https://github.com/veloserve/veloserve/releases/download/$PANEL/SHA256SUMS.sig")"
    case "$status" in
        200) signed "$PANEL" velopanel-linux-aarch64.tar.gz velopanel.tar.gz ;;
        404) echo "$PANEL is not public: the demo has no VeloPanel." ;;
        *) die "cannot tell whether $PANEL is public (status $status)." ;;
    esac
fi
size="$(cat "$out"/{unkernel.wasm,_chunks/core.mjs,web.mjs} | gzip -c | wc -c)"
size=$((size + $(cat "$out"/{alpine.erofs,veloserve.tar.gz} website/demo/runtime.tar.gz | wc -c)))
panel=0
[[ ! -f "$out/velopanel.tar.gz" ]] || panel="$(wc -c < "$out/velopanel.tar.gz")"
printf '{"version":"%s","megabytes":%d,"panelMegabytes":%d}\n' "$version" \
    $(((size + 500000) / 1000000)) $(((panel + 500000) / 1000000)) > "$out/demo.json"
cat "$out/demo.json"

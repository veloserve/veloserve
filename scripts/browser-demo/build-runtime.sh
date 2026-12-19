#!/usr/bin/env bash
# Builds website/demo/runtime.tar.gz: what the browser demo needs besides VeloServe itself.
# These are unmodified ARM64 files from Alpine (PHP) and Debian (glibc). Run it to update PHP, with
# podman or docker, and commit the result together with runtime.txt.
set -euo pipefail

cd "$(dirname "$0")/../.."
engine="$(command -v podman || command -v docker)" || { echo "Needs podman or docker." >&2; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

"$engine" run --rm -v "$work:/out:Z" docker.io/library/alpine:3.24 sh -euc '
    repo=https://dl-cdn.alpinelinux.org/alpine/v3.24
    apk -q --arch aarch64 --root /r --initdb --no-scripts --no-cache --keys-dir /usr/share/apk/keys/aarch64 \
        -X $repo/main -X $repo/community add php84-cgi
    mkdir -p /out/opt/php/lib /out/usr/bin
    cp /r/usr/bin/php-cgi84 /out/opt/php/
    cp -P /r/usr/lib/*.so* /out/opt/php/lib/
    rm -f /out/opt/php/lib/libpcre2-posix* /out/opt/php/lib/libcrypto* /out/opt/php/lib/libssl*
    apk --root /r --arch aarch64 info -v 2>/dev/null | grep -vE "^(apk|ca-cert|alpine-|busybox|ssl_client|scanelf|libcrypto|libssl|libapk)" | sort | sed "s/^/Alpine 3.24: /" > /out/runtime.txt
    chmod -R a+rwX /out'
"$engine" run --rm -v "$work:/out:Z" docker.io/library/debian:trixie-slim sh -euc '
    dpkg --add-architecture arm64; apt-get update -qq; cd /tmp
    apt-get download -qq libc6:arm64 libgcc-s1:arm64
    mkdir d; for f in *.deb; do dpkg-deb -x "$f" d; echo "Debian 13: ${f%_arm64.deb}" >> /out/runtime.txt; done
    mkdir -p /out/lib/aarch64-linux-gnu
    for f in ld-linux-aarch64.so.1 libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 libgcc_s.so.1; do
        cp -L "d/usr/lib/aarch64-linux-gnu/$f" /out/lib/aarch64-linux-gnu/
    done
    chmod -R a+rwX /out'
ln -s aarch64-linux-gnu/ld-linux-aarch64.so.1 "$work/lib/ld-linux-aarch64.so.1"
printf '#!/bin/sh\nLD_LIBRARY_PATH=/opt/php/lib exec /opt/php/php-cgi84 "$@"\n' > "$work/usr/bin/php-cgi"
chmod 755 "$work/usr/bin/php-cgi" "$work/opt/php/php-cgi84" "$work/lib/aarch64-linux-gnu/"*

mv "$work/runtime.txt" website/demo/runtime.txt
tar -C "$work" --mode='u+rwX,go+rX,go-w' --owner=0 --group=0 --sort=name --mtime=2026-01-01 -cf - lib opt usr | gzip -9n > website/demo/runtime.tar.gz
ls -l website/demo/runtime.tar.gz
cat website/demo/runtime.txt

#!/usr/bin/env bash
# Prepares the VeloPanel release the browser demo uses.
#
#   scripts/browser-demo/publish-panel.sh <ARM64 velopanel binary> panel-demo-2
#
# It creates a draft, which only maintainers see. "scripts/sign-release.sh release <tag>" signs it and
# makes it public. That cannot be undone: whoever downloaded the binary keeps it. Then set PANEL in
# fetch.sh to the tag, or deploy the website again if it is already there.
set -euo pipefail

[[ $# -eq 2 && -f "$1" && "$2" =~ ^panel-demo-[0-9]+$ ]] || { sed -n '2,9s/^# \{0,1\}//p' "$0"; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# Machine type 183 is ARM64.
[[ "$(od -An -tu2 -j18 -N2 "$1" | tr -d ' ')" == 183 ]] || { echo "Error: $1 is not for ARM64." >&2; exit 1; }
install -m755 "$1" "$work/velopanel"
tar -C "$work" --owner=0 --group=0 -czf "$work/velopanel-linux-aarch64.tar.gz" velopanel

# A prerelease never becomes "latest", so the installer and the docs do not see it.
gh release create "$2" -R veloserve/veloserve --draft --prerelease --title "VeloPanel for the browser demo ($2)" \
    --notes "The VeloPanel build that runs in https://veloserve.io/demo. Not for servers: it is made for the demo only and gets no updates.

VeloPanel is proprietary and not covered by this repository's MIT license. The source archives GitHub adds below contain VeloServe, not VeloPanel." \
    "$work/velopanel-linux-aarch64.tar.gz"

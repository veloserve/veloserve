#!/usr/bin/env bash
# Signs releases so that install.sh can tell them from files somebody else put on GitHub.
#
#   scripts/sign-release.sh new-key            create the signing key and put its public half into
#                                              install.sh (once)
#   scripts/sign-release.sh release <tag>...   sign the files of these releases, upload the
#                                              signature, and publish the release if it is a draft
#
# The private key stays on the maintainer's computer, encrypted with a passphrase. Never put it on
# GitHub: protecting customers when GitHub access is lost is its whole purpose.
set -euo pipefail

REPO="${VELOSERVE_REPO:-veloserve/veloserve}"
KEY="${VELOSERVE_RELEASE_KEY:-$HOME/.config/veloserve/release-key.pem}"
root="$(cd "$(dirname "$0")/.." && pwd)"
PUBLIC_KEY="$root/website/release-key.pem"

die() { echo "Error: $*" >&2; exit 1; }

new_key() {
    [[ ! -e "$KEY" ]] || die "$KEY already exists."
    mkdir -p "$(dirname "$KEY")"
    echo "Choose a passphrase for the signing key, and store it in your password manager."
    local body file
    tmp="$(umask 077; mktemp "$KEY.XXXXXX")"
    # A failed or cancelled prompt must not leave a half-made key behind.
    trap 'rm -f "$tmp"' EXIT
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -aes-256-cbc -out "$tmp" ||
        die "no key was created."
    echo "Once more, to read the public half:"
    openssl pkey -in "$tmp" -pubout -out "$PUBLIC_KEY" || die "no key was created."
    mv "$tmp" "$KEY"

    body="$(grep -v -- '-----' "$PUBLIC_KEY")"
    for file in scripts/install.sh website/install.sh; do
        awk -v body="$body" '
            /-----BEGIN PUBLIC KEY-----/ { print; print body; skip = 1; next }
            /-----END PUBLIC KEY-----/   { skip = 0 }
            !skip' "$root/$file" > "$root/$file.new"
        cat "$root/$file.new" > "$root/$file"
        rm "$root/$file.new"
    done
    echo
    echo "Private key: $KEY"
    echo "Back this file up outside GitHub. Without it no new release can be signed until install.sh"
    echo "gets a new key."
    echo "Public key: now in website/release-key.pem and both install.sh files. Commit those three."
}

# With the key customers check against, so a wrong private key is noticed here and not by them.
verify_signature() {
    openssl dgst -sha256 -verify "$PUBLIC_KEY" -signature SHA256SUMS.sig SHA256SUMS
}

publish() {
    if [[ "$(gh release view "$1" -R "$REPO" --json isDraft --jq .isDraft)" == "true" ]]; then
        gh release edit "$1" -R "$REPO" --draft=false
        echo "$1 is now public."
        # Opens the pull request with the new links. It also runs every day.
        gh workflow run update-release-version.yml -R "$REPO" ||
            echo "Could not start the update of the links. It runs tomorrow by itself."
    fi
}

sign_release() {
    local tag="$1" dir
    dir="$work/$tag"
    mkdir "$dir"
    echo "== $tag"
    gh release download "$tag" -R "$REPO" -D "$dir"
    cd "$dir"
    if [[ -f SHA256SUMS.sig ]]; then
        # Signing again would also approve files that somebody replaced since.
        verify_signature && sha256sum -c SHA256SUMS ||
            die "$tag has a signature that does not match its files. Find out why before signing."
        echo "$tag is already signed."
        publish "$tag"
        return
    fi
    rm -f SHA256SUMS
    sha256sum -- * > ../SHA256SUMS
    mv ../SHA256SUMS .
    cat SHA256SUMS
    KEY_PASSPHRASE="$passphrase" openssl dgst -sha256 -sign "$KEY" -passin env:KEY_PASSPHRASE \
        -out SHA256SUMS.sig SHA256SUMS || die "$tag was not signed."
    verify_signature || die "$KEY does not belong to $PUBLIC_KEY. $tag was not signed."
    gh release upload "$tag" -R "$REPO" --clobber SHA256SUMS SHA256SUMS.sig
    publish "$tag"
}

case "${1:-}" in
    new-key)
        new_key
        ;;
    release)
        shift
        [[ $# -gt 0 ]] || die "name at least one release, such as v1.1.0"
        [[ -f "$KEY" ]] || die "$KEY not found."
        read -rsp "Passphrase of the signing key: " passphrase
        echo
        work="$(mktemp -d)"
        trap 'rm -rf "$work"' EXIT
        for tag in "$@"; do sign_release "$tag"; done
        ;;
    *)
        sed -n '2,11s/^# \{0,1\}//p' "$0"
        exit 1
        ;;
esac

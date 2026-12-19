#!/usr/bin/env bash
# Points the README, docs, website and installer at a released version.
#
#   scripts/update-release-version.sh            the latest public release
#   scripts/update-release-version.sh <tag>      this release, such as v1.1.0
#
# Changes only download links, commands and version labels. Sentences about what a version can do
# are listed at the end, because a person has to check them.
#
# .github/workflows/update-release-version.yml runs this and opens a pull request.
set -euo pipefail

REPO="${VELOSERVE_REPO:-veloserve/veloserve}"
cd "$(dirname "$0")/.."

die() { echo "Error: $*" >&2; exit 1; }

tag="${1:-$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" | jq -r .tag_name)}"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a release version: $tag"
new="${tag#v}"
old="$(sed -nE 's/.*badge\/version-([0-9.]+)-.*/\1/p' README.md)"
[[ -n "$old" ]] || die "no version badge in README.md."

if [[ "$new" == "$old" ]]; then
    echo "Already at $old."
    exit 0
fi
# A fix for an older version must not take the links back.
[[ "$(printf '%s\n' "$old" "$new" | sort -V | tail -1)" == "$new" ]] || {
    echo "$new is older than $old. Nothing changed."
    exit 0
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
for file in SHA256SUMS SHA256SUMS.sig; do
    curl -fsSL -o "$work/$file" "https://github.com/$REPO/releases/download/$tag/$file" ||
        die "$tag has no $file. Is it signed?"
done
openssl dgst -sha256 -verify website/release-key.pem -signature "$work/SHA256SUMS.sig" \
    "$work/SHA256SUMS" >&2 || die "the signature of $tag is wrong."

mapfile -t files < <(git ls-files README.md 'docs/*.md' 'docs-site/docs/*.md' website/index.html \
    website/install.sh scripts/install.sh | grep -v 'docs/changelog\.md$')
NEW="$new" perl -pi -e '
    my $v = qr/\d+\.\d+\.\d+/;
    s{releases/download/v$v/veloserve-v$v-}{releases/download/v$ENV{NEW}/veloserve-v$ENV{NEW}-}g;
    s{(tar -xzf veloserve-v)$v}{$1$ENV{NEW}}g;
    s{(badge/version-)$v}{$1$ENV{NEW}}g;
    s{(git checkout v)$v}{$1$ENV{NEW}}g;
    s{(version="v)$v("\s+# Fallback)}{$1$ENV{NEW}$2}g;
    s{(`VeloServe/)$v`}{$1$ENV{NEW}`}g;
    if ($ARGV eq "website/index.html") {
        s{\bv$v( Released)}{v$ENV{NEW}$1}g;
        s{(VeloServe v)$v}{$1$ENV{NEW}}g;
    }
' "${files[@]}"

# Every linked file must be part of the signed release.
while read -r name; do
    awk -v name="$name" '$2 == name {found = 1} END {exit !found}' "$work/SHA256SUMS" ||
        die "$tag has no file $name."
done < <(grep -hoE "releases/download/$tag/[A-Za-z0-9._-]+" "${files[@]}" | sed 's|.*/||' | sort -u)

echo "Updated from $old to $new."
grep -q "^## $new\b" docs-site/docs/changelog.md || echo "To do: docs-site/docs/changelog.md has no section for $new."
if grep -nF "$old" "${files[@]}" > "$work/left"; then
    echo "To do: these lines still name $old. Check whether they are true for $new:"
    cut -c1-160 "$work/left" | sed 's/^/    /'
fi
if grep -nF "rom $new" "${files[@]}" > "$work/from"; then
    echo "To do: these lines announce $new. It is released now, so drop the notes:"
    cut -c1-160 "$work/from" | sed 's/^/    /'
fi

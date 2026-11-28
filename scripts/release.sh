#!/bin/sh
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
arch="$(uname -m)"
app="$root/dist.noindex/Heimlich.app"
zip="$root/dist.noindex/Heimlich-$version-$arch.zip"

"$root/scripts/bundle.sh" >/dev/null

rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"

echo "version: $version"
echo "arch:    $arch"
echo "file:    $zip"
echo "size:    $(du -h "$zip" | cut -f1)"
echo "sha256:  $(shasum -a 256 "$zip" | cut -d' ' -f1)"

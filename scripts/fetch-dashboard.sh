#!/usr/bin/env bash
#
# Fetch the dashboard dashboard.lock pins into dashboard/package. HappyView
# embeds and serves its dist/embedded.
#
# The integrity is half of the pin: the tarball must hash to it, whichever
# source it came from.
#
#   $1                           destination directory (default: dashboard/package)
#   HAPPYVIEW_DASHBOARD_TARBALL  a local copy of the tarball, for offline builds
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
lock="$root/dashboard.lock"

read_pin() {
  sed -n "s/^$1[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$lock"
}

version=$(read_pin version)
integrity=$(read_pin integrity)
if [ -z "$version" ] || [ -z "$integrity" ]; then
  echo "$lock names no version or no integrity" >&2
  exit 1
fi

dest=${1:-$root/dashboard/package}

if [ -f "$dest/.integrity" ] && [ "$(cat "$dest/.integrity")" = "$integrity" ]; then
  echo "@happyview/dashboard $version already at $dest"
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -n "${HAPPYVIEW_DASHBOARD_TARBALL:-}" ]; then
  cp "$HAPPYVIEW_DASHBOARD_TARBALL" "$tmp/package.tgz"
else
  curl -fsSL --retry 5 --retry-all-errors --retry-delay 5 --connect-timeout 20 --max-time 300 \
    -o "$tmp/package.tgz" "https://registry.npmjs.org/@happyview/dashboard/-/dashboard-$version.tgz"
fi

got="sha512-$(openssl dgst -sha512 -binary "$tmp/package.tgz" | openssl base64 -A)"
if [ "$got" != "$integrity" ]; then
  echo "the tarball hashes $got, and the pin names $integrity" >&2
  exit 1
fi

rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$tmp/package.tgz" -C "$dest" --strip-components=1

if ! grep -qF "\"version\":\"$version\"" "$dest/dist/embedded/version.json"; then
  echo "$dest/dist/embedded was not built from $version" >&2
  exit 1
fi

printf '%s' "$integrity" > "$dest/.integrity"
echo "@happyview/dashboard $version fetched to $dest"

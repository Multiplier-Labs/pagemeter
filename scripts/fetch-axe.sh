#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Download axe-core for the accessibility tests (tests/a11y.rs).
#
# axe-core (https://github.com/dequelabs/axe-core) is licensed MPL-2.0. It's a
# test-time tool only: it's downloaded here, injected into pages by the test
# harness, and never committed to this repository or shipped in the binary.
#
# Usage: scripts/fetch-axe.sh [dest]   (default: target/axe/axe.min.js)
# The tarball is pinned by version and its npm SHA-512 integrity hash.
set -eu

VERSION=4.14.1
INTEGRITY=sha512-FHfa+lmNjQZfJz1q8wKqIDwC6DExcHt/pkjNQb09a3NPjCKg2rhu5qb2S4r76ASyFNNtuFooJpZe37OgudVGtQ==
URL="https://registry.npmjs.org/axe-core/-/axe-core-${VERSION}.tgz"
DEST=${1:-target/axe/axe.min.js}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

curl -fsSL -o "$tmp/axe.tgz" "$URL"
actual="sha512-$(openssl dgst -sha512 -binary "$tmp/axe.tgz" | base64 | tr -d '\n')"
if [ "$actual" != "$INTEGRITY" ]; then
  echo "axe-core ${VERSION}: integrity mismatch" >&2
  echo "  expected $INTEGRITY" >&2
  echo "  got      $actual" >&2
  exit 1
fi

# Extract only the minified script; nothing from the archive runs.
tar -xzf "$tmp/axe.tgz" -C "$tmp" package/axe.min.js
mkdir -p "$(dirname "$DEST")"
cp "$tmp/package/axe.min.js" "$DEST"
echo "axe-core ${VERSION} -> $DEST"

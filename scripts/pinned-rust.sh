#!/usr/bin/env bash
# Prints the Rust toolchain the enclave image builds the node with: the one default `image/Dockerfile` gives
# `ARG RUST_VERSION=`. `test-production` checks the production build on it, and the image job runs this script, so a
# Dockerfile change that leaves no single plain version fails on its own pull request. Exits 1, saying what it read,
# otherwise.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
versions=$(sed -n 's/^ARG RUST_VERSION=//p' "$root/image/Dockerfile")
if [[ "$(wc -l <<<"$versions" | tr -d ' ')" != 1 || ! "$versions" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "image/Dockerfile must give ARG RUST_VERSION= one plain version; it gives: ${versions:-none}" >&2
  exit 1
fi
echo "$versions"

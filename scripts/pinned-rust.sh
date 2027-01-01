#!/usr/bin/env bash
# This script prints the Rust toolchain version that the enclave image builds the node with. The version is the default
# that `image/Dockerfile` gives `ARG RUST_VERSION=`.
#
# The `test-production` job checks the production build on that version, and the image job runs this script. A
# Dockerfile change that leaves no single plain version therefore fails on its own pull request.
#
# The script exits with status 1, and prints what it read, unless the Dockerfile gives exactly one `ARG RUST_VERSION=`
# line whose value is a plain `MAJOR.MINOR.PATCH` version.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
versions=$(sed -n 's/^ARG RUST_VERSION=//p' "$root/image/Dockerfile")
if [[ "$(wc -l <<<"$versions" | tr -d ' ')" != 1 || ! "$versions" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "image/Dockerfile must give ARG RUST_VERSION= one plain version; it gives: ${versions:-none}" >&2
  exit 1
fi
echo "$versions"

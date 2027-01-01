#!/usr/bin/env bash
# Builds `engine-guest`, the host tool of the replay dispute guest (`guest/host`), into
# <target-dir>/release/engine-guest. The build uses the Rust toolchain that `scripts/pinned-rust.sh` prints, which is
# the toolchain that `image/Dockerfile` pins.
#
# SP1's prover compiles protobuf definitions, so the build needs `protoc`. The script downloads a pinned release of
# `protoc` once, checks the archive against its SHA-256, and unpacks it into GUEST_PROTOC_DIR, which is
# `target/guest-protoc` by default. The pin covers Linux on x86_64 and macOS on Apple silicon only, and the script
# fails on any other platform.
#
# This script does not build the guest program. `scripts/build-guest.sh` builds it.
#
# Needs curl, unzip and rustup with the pinned toolchain.
#
# Usage: scripts/build-guest-host.sh <target-dir>
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
target_dir="${1:?usage: build-guest-host.sh <target-dir>}"
protoc_dir="${GUEST_PROTOC_DIR:-$root/target/guest-protoc}"
release=v36.2
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    archive=protoc-36.2-linux-x86_64.zip
    sha256=121f6c7afe1d4d0e3ea6aab9432038599250134cbf4474cb1167d2c7decd4278 ;;
  Darwin-arm64)
    archive=protoc-36.2-osx-aarch_64.zip
    sha256=9cd98a532c5c5e0c4161314de0225de27e4c8a323917b6ea7b1b714d3ae23466 ;;
  *) echo "build-guest-host: protoc is pinned for Linux on x86_64 and macOS on Apple silicon only" >&2; exit 1 ;;
esac
digest() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

if [[ "$(cat "$protoc_dir/.sha256" 2>/dev/null)" != "$sha256" ]]; then
  rm -rf "$protoc_dir"
  mkdir -p "$protoc_dir"
  "$root/image/retry" curl -fsSL -o "$protoc_dir/$archive" \
    "https://github.com/protocolbuffers/protobuf/releases/download/$release/$archive"
  got="$(digest "$protoc_dir/$archive")"
  [[ "$got" == "$sha256" ]] || { echo "build-guest-host: protoc's SHA-256 is $got, not $sha256" >&2; exit 1; }
  unzip -q -o "$protoc_dir/$archive" -d "$protoc_dir"
  rm "$protoc_dir/$archive"
  echo "$sha256" > "$protoc_dir/.sha256"
fi

PROTOC="$protoc_dir/bin/protoc" cargo "+$("$root/scripts/pinned-rust.sh")" build --release --locked \
  --manifest-path "$root/guest/host/Cargo.toml" --target-dir "$target_dir"
echo "build-guest-host: $target_dir/release/engine-guest"

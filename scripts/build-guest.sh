#!/usr/bin/env bash
# Builds the replay dispute's step as an SP1 guest (guest/program) for SP1's riscv64im-succinct-zkvm-elf target, as
# `sp1-build` 6.10.0 builds a guest: SP1's Rust toolchain, its image base address and its flags, with no rustup
# target. Writes the ELF to <out-dir>/engine-guest and prints its SHA-256.
#
# SP1's toolchain downloads once at a pinned tag, checked against its SHA-256, into GUEST_TOOLCHAIN_DIR (by default
# target/guest-toolchain); it is pinned for Linux on x86_64 and macOS on Apple silicon only. Cargo is the image's
# pinned toolchain's (`scripts/pinned-rust.sh`), so its unit hashes do not follow the caller's. The build maps the
# checkout, Cargo's home and the toolchain to fixed names, so a commit builds to the same bytes from any checkout path
# on one platform; the release builds it twice and fails if the two differ. Cargo hashes the path of a dependency
# outside the workspace, engine-core's, into each crate's symbol names, so the build reads the checkout through a link
# at one fixed path, /tmp/engine-guest-checkout, which one build at a time holds.
#
# A release's program is built on Linux on x86_64. A build on macOS on Apple silicon runs, but its program hash differs
# from the release's, and the script warns.
#
# Needs curl, tar and rustup with the pinned toolchain (`rustup toolchain install "$(scripts/pinned-rust.sh)"
# --profile minimal`).
#
# Usage: scripts/build-guest.sh <out-dir>
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="${1:?usage: build-guest.sh <out-dir>}"
toolchain="${GUEST_TOOLCHAIN_DIR:-$root/target/guest-toolchain}"
target_dir="${GUEST_TARGET_DIR:-$root/target/guest}"
tag=succinct-1.96.0-64bit-v3
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    triple=x86_64-unknown-linux-gnu
    sha256=23905647c8ba007bed72e9207ceada06d08023f4dca73c87a122acbe7468ce07 ;;
  Darwin-arm64)
    triple=aarch64-apple-darwin
    sha256=a8e9e9695af87d8d1277e7febb8ca238004d634ff489158b32fe04e71fea63b3 ;;
  *) echo "build-guest: SP1's toolchain is pinned for Linux on x86_64 and macOS on Apple silicon only" >&2; exit 1 ;;
esac
if [[ "$(uname -s)-$(uname -m)" != Linux-x86_64 ]]; then
  echo "build-guest: warning: a release's program is built on Linux on x86_64; a build here gives another program hash" >&2
fi
digest() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

# The toolchain, once: a directory holding the pinned archive's rustc, marked by the archive's SHA-256.
if [[ "$(cat "$toolchain/.sha256" 2>/dev/null)" != "$sha256" ]]; then
  rm -rf "$toolchain"
  mkdir -p "$toolchain"
  archive="$toolchain/rust-toolchain.tar.gz"
  "$root/image/retry" curl -fsSL -o "$archive" \
    "https://github.com/succinctlabs/rust/releases/download/$tag/rust-toolchain-$triple.tar.gz"
  got="$(digest "$archive")"
  [[ "$got" == "$sha256" ]] || { echo "build-guest: the toolchain archive's SHA-256 is $got, not $sha256" >&2; exit 1; }
  tar -xzf "$archive" -C "$toolchain"
  rm "$archive"
  echo "$sha256" > "$toolchain/.sha256"
fi

cargo_toolchain="$("$root/scripts/pinned-rust.sh")"
fixed=/tmp/engine-guest-checkout
if [[ -e "$fixed" && ! -L "$fixed" ]]; then
  echo "build-guest: $fixed is not a link; remove it so the build can read the checkout through it" >&2
  exit 1
fi
ln -sfn "$root" "$fixed"
# The flags `sp1-build` sets: atomics lowered to plain loads and stores, SP1's image base
# (`sp1_primitives::consts::STACK_TOP`, 0x7800_0000), a panic that aborts, the custom `getrandom` backend the engine
# never calls, and its scheduling. Then the path maps. CARGO_ENCODED_RUSTFLAGS separates flags with 0x1f, so a path
# with a space stays one flag.
sep=$'\x1f'
flags="-C${sep}passes=lower-atomic${sep}-C${sep}link-arg=--image-base=2013265920${sep}-C${sep}panic=abort"
flags+="${sep}--cfg${sep}getrandom_backend=\"custom\""
flags+="${sep}-C${sep}llvm-args=-misched-prera-direction=bottomup${sep}-C${sep}llvm-args=-misched-postra-direction=bottomup"
flags+="${sep}--remap-path-prefix=$fixed=/engine${sep}--remap-path-prefix=$root=/engine"
flags+="${sep}--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
flags+="${sep}--remap-path-prefix=$toolchain=/toolchain"
RUSTC="$toolchain/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_ENCODED_RUSTFLAGS="$flags" \
  cargo "+$cargo_toolchain" build --manifest-path "$fixed/guest/program/Cargo.toml" --release --locked \
  --target riscv64im-succinct-zkvm-elf --target-dir "$target_dir"
if [[ "$(readlink "$fixed")" != "$root" ]]; then
  echo "build-guest: another build moved $fixed to $(readlink "$fixed") during this one; build again" >&2
  exit 1
fi

mkdir -p "$out"
cp "$target_dir/riscv64im-succinct-zkvm-elf/release/engine-guest" "$out/engine-guest"
echo "build-guest: $out/engine-guest, SHA-256 $(digest "$out/engine-guest")"

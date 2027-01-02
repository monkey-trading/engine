#!/usr/bin/env bash
# Builds the browser verifier, `crates/verify-wasm`, into an npm package directory. The directory holds the WebAssembly
# module, the JavaScript glue and the TypeScript types that wasm-bindgen generates for it, `package.json`, and a
# `SHA256SUMS` file that covers all of them. The out-dir must be new or empty.
#
# The release build uses the pinned Rust toolchain and the pinned wasm-bindgen CLI that this script names. It maps the
# build's paths to fixed names. A commit therefore builds to the same bytes on any x86_64 Linux machine, from any
# checkout path, including a path that contains spaces. CI builds the package twice on separate runners, the second
# time from a path that contains a space, and fails if the two builds differ. A build on another host is not checked
# and may differ.
#
# A release build fails when the module and the glue together exceed 1,500,000 bytes gzipped. With `--dev`, the
# script instead builds with the dev profile and the active toolchain, and does not check the size. `--dev` is for
# the dev scenario only.
#
# Needs rustup with the pinned toolchain and its wasm32-unknown-unknown target. Install them with
# `rustup toolchain install 1.99.1 --profile minimal --target wasm32-unknown-unknown`. Also needs wasm-bindgen-cli at
# the pinned version, which `cargo install wasm-bindgen-cli --version 0.2.129 --locked` installs.
#
# Usage: scripts/build-wasm-verifier.sh [--dev] <out-dir>
set -euo pipefail

rust_toolchain=1.99.1
# The version of the `wasm-bindgen` crate in `Cargo.toml`. The CLI must have exactly this version.
wasm_bindgen_version=0.2.129
max_gzip_bytes=1500000

root="$(cd "$(dirname "$0")/.." && pwd)"
dev=false
if [[ "${1:-}" == --dev ]]; then
  dev=true
  shift
fi
out="${1:?usage: build-wasm-verifier.sh [--dev] <out-dir>}"
if [[ -e "$out" && -n "$(ls -A "$out")" ]]; then
  echo "$out is not empty: the package goes into a new or empty directory" >&2
  exit 1
fi

if [[ "$(wasm-bindgen --version)" != "wasm-bindgen $wasm_bindgen_version" ]]; then
  echo "wasm-bindgen $wasm_bindgen_version is required: cargo install wasm-bindgen-cli --version $wasm_bindgen_version --locked" >&2
  exit 1
fi

target_dir="$root/target/wasm-verifier"
if $dev; then
  cargo=(cargo)
  profile=dev
  built="$target_dir/wasm32-unknown-unknown/debug/engine_verify_wasm.wasm"
else
  cargo=(cargo "+$rust_toolchain")
  profile=wasm
  built="$target_dir/wasm32-unknown-unknown/wasm/engine_verify_wasm.wasm"
  # Panic messages carry source paths. These fixed names keep the checkout and Cargo home locations out of them.
  # CARGO_ENCODED_RUSTFLAGS separates flags with the byte 0x1f, so a path that contains a space stays one flag.
  # RUSTFLAGS splits on whitespace instead. Cargo also ignores any RUSTFLAGS in the caller's environment when
  # CARGO_ENCODED_RUSTFLAGS is set.
  unit_sep=$'\x1f'
  export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$root=/engine${unit_sep}--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
fi
"${cargo[@]}" build --manifest-path "$root/Cargo.toml" -p engine-verify-wasm --locked \
  --target wasm32-unknown-unknown --profile "$profile" --target-dir "$target_dir"

mkdir -p "$out"
wasm-bindgen --target web --out-dir "$out" --out-name engine_verify \
  --remove-name-section --remove-producers-section "$built"

version="$(sed -n '/^\[workspace.package\]/,/^\[/ s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")"
cat > "$out/package.json" <<JSON
{
  "name": "engine-verify",
  "version": "$version",
  "description": "The engine's verifier for browsers: attestations, signed responses, and signed stream frames",
  "license": "Apache-2.0",
  "private": true,
  "type": "module",
  "main": "engine_verify.js",
  "types": "engine_verify.d.ts",
  "files": ["engine_verify_bg.wasm", "engine_verify_bg.wasm.d.ts", "engine_verify.js", "engine_verify.d.ts"],
  "sideEffects": false
}
JSON

files=(engine_verify_bg.wasm engine_verify_bg.wasm.d.ts engine_verify.js engine_verify.d.ts package.json)
if command -v sha256sum >/dev/null; then
  (cd "$out" && sha256sum "${files[@]}" > SHA256SUMS)
else
  (cd "$out" && shasum -a 256 "${files[@]}" > SHA256SUMS)
fi

gzipped=$(( $(gzip -9 -n -c "$out/engine_verify_bg.wasm" | wc -c) + $(gzip -9 -n -c "$out/engine_verify.js" | wc -c) ))
echo "engine-verify $version ($profile): $gzipped bytes gzipped"
cat "$out/SHA256SUMS"
if ! $dev && (( gzipped > max_gzip_bytes )); then
  echo "the module and glue are $gzipped bytes gzipped, over the $max_gzip_bytes limit" >&2
  exit 1
fi

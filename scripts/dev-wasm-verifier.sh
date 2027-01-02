#!/usr/bin/env bash
# The browser verifier's dev scenario: build the WebAssembly package (or take one already built),
# write the attestation fixtures for the hybrid identity engine-wire's vectors are signed by, its
# address and ML-DSA-65 key, with the encryption key engine-wire's wrap vectors wrap to, and check every fixture and
# vector with both the package under Node and the `engine` CLI:
#   1. the test-signed report verifies and names its release and ML-DSA key, also from a list that
#      starts with the previous release; a v1 bundle of the address alone, a v2 bundle served without
#      its ML-DSA key or with another, a mock quote, a version 2 report,
#      an unlisted configuration hash, an altered
#      measurement, a corrupted report signature, a CPU model the release does not list, a CPUID
#      outside its VCEK's product line, a VCEK or an intermediate naming another product, a TCB
#      below its model's minimum, a release without Secure TSC, a revoked intermediate, a VCEK for
#      another chip, a stale or not yet valid revocation list, and a release list that does not
#      admit the quote fail;
#   2. the verified identity is the vectors' signer: each signed response, under both signatures,
#      and stream connection ends as its vector records, so a response whose ML-DSA signature is
#      stripped, altered, swapped from another response or another key's fails, and answers from any
#      other key, an unattested signer or ML-DSA key, fail;
#   3. a mock attestation reads only through the development entry point, which says it is a mock;
#   4. each wrap vector's request and stream ops, wrapped with its entropy to the verified attestation's encryption
#      key, are the vector's bytes, and its answers and frames open to its plaintext; an attestation of a release
#      from before the encryption key, a v2 bundle, verifies and wraps nothing.
# Every verdict and message must match the CLI's, and every wrap the vector's. Passes with
# `PASS: wasm and native verdicts match on N fixtures`.
#
# Needs Cargo with the wasm32-unknown-unknown target, wasm-bindgen-cli at the version
# scripts/build-wasm-verifier.sh pins, and Node 18 or later; no hardware, vendor account, or
# network.
#
# Usage: scripts/dev-wasm-verifier.sh [package-dir]
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

package="${1:-}"
if [[ -z "$package" ]]; then
  "$root/scripts/build-wasm-verifier.sh" --dev "$work/package"
  package="$work/package"
fi
cargo build --manifest-path "$root/Cargo.toml" -p engine-node --bin engine --locked --quiet
engine="$(cargo metadata --manifest-path "$root/Cargo.toml" --format-version 1 --no-deps \
  | node -e 'process.stdout.write(JSON.parse(require("fs").readFileSync(0)).target_directory)')/debug/engine"

vectors="$root/crates/wire/tests/vectors.json"
wrap_vectors="$root/crates/wire/tests/wrap_vectors.json"
field() { node -e 'process.stdout.write(JSON.parse(require("fs").readFileSync(process.argv[1]))[process.argv[2]])' "$1" "$2"; }
cargo run --manifest-path "$root/Cargo.toml" -p engine-verify --features test-fixtures --example verifier_fixtures \
  --locked --quiet -- "$work/fixtures" "$(field "$vectors" signer)" "$(field "$vectors" pq_public_key)" \
  "$(field "$wrap_vectors" encryption_key)"

RUST_BACKTRACE=0 RUST_LIB_BACKTRACE=0 node "$root/scripts/dev-wasm-verifier.mjs" \
  "$package" "$engine" "$work/fixtures" "$vectors" "$work/answers" "$wrap_vectors"

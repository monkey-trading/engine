#!/usr/bin/env bash
# This script is the dev scenario of the browser verifier. It checks that the WebAssembly package and the `engine`
# CLI reach the same verdict, with the same message, on every attestation fixture and every `engine-wire` vector.
#
# The script builds the WebAssembly package, or uses a package that is already built. It then writes the attestation
# fixtures for the hybrid identity that signs the `engine-wire` vectors. That identity is an address and an ML-DSA-65
# key. The script checks every fixture and vector with the package under Node and with the CLI. Its checks are:
#   1. The test-signed report verifies, and the verdict names its release and ML-DSA key. The report also verifies
#      against a list of releases that starts with the previous release. Reports of version 5 and version 6 verify.
#      These cases must fail:
#        - a v1 bundle that holds the address alone;
#        - a v2 bundle served without its ML-DSA key, and one served with another key;
#        - a mock quote;
#        - a report of version 2 or version 7;
#        - a report from a family 1Ah CPU, and a report signed with a VLEK;
#        - an unlisted configuration hash;
#        - an altered measurement;
#        - a corrupted report signature;
#        - a CPU model that the release does not list;
#        - a CPUID outside the product line of its VCEK;
#        - a VCEK or an intermediate that names another product;
#        - a TCB below the minimum of its model;
#        - a release without Secure TSC;
#        - a revoked intermediate;
#        - a VCEK for another chip;
#        - a revocation list that is stale or not yet valid;
#        - a list of releases that does not admit the quote.
#   2. The verified identity is the signer of the vectors. Each signed response and each stream connection, under
#      both signatures, ends as its vector records. A response fails when its ML-DSA signature is stripped, altered,
#      or swapped from another response or from another key. Answers from any other key fail, and so do answers from
#      an unattested signer or an unattested ML-DSA key.
#   3. A mock attestation reads only through the development entry point, which says that it is a mock.
#
# Every verdict and message of the package must match the CLI's. The script ends with
# `PASS: wasm and native verdicts match on N fixtures`. Unless the caller gives a package, the script builds a
# development package with `scripts/build-wasm-verifier.sh --dev`. It does not test the production package.
#
# The script needs Cargo with the wasm32-unknown-unknown target, wasm-bindgen-cli at the version that
# `scripts/build-wasm-verifier.sh` pins, and Node 18 or later. It needs no hardware, no vendor account and no network.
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
field() { node -e 'process.stdout.write(JSON.parse(require("fs").readFileSync(process.argv[1]))[process.argv[2]])' "$vectors" "$1"; }
cargo run --manifest-path "$root/Cargo.toml" -p engine-verify --features test-fixtures --example verifier_fixtures \
  --locked --quiet -- "$work/fixtures" "$(field signer)" "$(field pq_public_key)"

RUST_BACKTRACE=0 RUST_LIB_BACKTRACE=0 node "$root/scripts/dev-wasm-verifier.mjs" \
  "$package" "$engine" "$work/fixtures" "$vectors" "$work/answers"

#!/usr/bin/env bash
# Runs the dev scenario of the attestation verifier. The scenario needs only Cargo. It uses no hardware, no vendor
# account and no network beyond loopback.
#
# A stand-in vendor key-distribution service on loopback issues a test certificate chain. The scenario then checks these
# results:
#   - A test-signed SEV-SNP report verifies against a release manifest, and the verifier names the release.
#   - A mock quote, an unlisted configuration, an altered measurement and an unattested checkpoint signer all fail.
#   - A hand-built log replays through `engine replay --attestation` without a `--signer` pin. One enclave key signed the
#     log's checkpoints and its signed withdrawal. The same command with a mismatched `--signer` fails. A v1
#     attestation, which binds no ML-DSA key, also fails.
#   - The node relays the collateral of the stand-in at `/v1/attestation/collateral`. With the stand-in stopped,
#     `engine verify-attestation` still verifies with `--collateral <the route>`, and with `--collateral <the route's
#     response saved to a file>`.
#   - A served VCEK for another chip fails, and so does a stale revocation list. Each failure names its reason.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root" && cargo build -p engine-node --locked --quiet)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  verify::tests -- --ignored --nocapture

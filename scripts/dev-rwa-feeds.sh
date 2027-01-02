#!/usr/bin/env bash
# Runs the dev scenario of the RWA price feeds, through a sequencer at the latest protocol version.
#
# Loopback stand-ins for the vendors Massive and TraderMade supply the quotes. The node reaches each stand-in
# over TLS with a certificate from a test CA, as it reaches the real vendors that are its price sources. The
# stand-ins price EUR-USD from both vendors. They price US 500 and gold from front futures contracts. They
# price Apple from Massive alone. Apple's market opens a few seconds into the run, and US 500 rolls onto its
# next contract a few seconds later. The written log then replays.
#
# It needs only Cargo. The vendors are local stand-ins, so the scenario uses no vendor account and no key.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  feeds::tests::rwa::dev_scenario_rwa_price_feeds -- --ignored --exact --nocapture

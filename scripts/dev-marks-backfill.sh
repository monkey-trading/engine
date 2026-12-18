#!/usr/bin/env bash
# The marks cache's provider backfill on a node's marks task under config/dev.toml's genesis, on loopback
# stand-ins for Coinbase's candles, Massive's aggregates and Alpaca's bars, with deterministic time and isolated
# temporary state:
#  1. a crypto, an FX, a futures and a share market each map to the provider their feed connection names, with
#     Alpaca serving the share while its key is held;
#  2. `/v1/markets/{id}/marks` serves each at 1m, 1h and 1d with depth, every bucket stated as
#     seeded_from_provider;
#  3. the futures market's bars before its roll come from the earlier contract, shifted by the roll's gap, and
#     those after it from the front contract;
#  4. the keys travel in headers and never in a URL, and Massive is never asked for the share;
#  5. a log mark takes over its own bucket as log_derived and leaves the rest as seeded.
# Needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  api::marks_tests::scenario::dev_scenario_every_market_class_backfills_from_its_provider_and_states_its_provenance
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

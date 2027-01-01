#!/usr/bin/env bash
# This script runs the dev scenario for the marks cache's provider backfill. The scenario runs on a node's marks
# task under the genesis of `config/dev.toml`. It uses loopback stand-ins for Coinbase's candles, Massive's
# aggregates and Alpaca's bars, deterministic time, and isolated temporary state. The scenario checks that:
#  1. A crypto market, an FX market, a futures market and a share market each map to the provider that their feed
#     connection names. Alpaca serves the share market while its key is held.
#  2. `/v1/markets/{id}/marks` serves each market at 1m, 1h and 1d with depth. Every bucket is stated as
#     `seeded_from_provider`.
#  3. The futures market's bars before its roll come from the earlier contract, shifted by the roll's gap. The bars
#     after the roll come from the front contract.
#  4. The keys travel in headers and never in a URL. Massive is never asked for the share market.
#  5. A log mark takes over its own bucket as `log_derived`, and leaves the other buckets as seeded.
#
# The script needs only Cargo.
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

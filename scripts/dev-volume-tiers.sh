#!/usr/bin/env bash
# This script is the dev scenario of volume tiers, which apply in protocol version `V59` and later. It runs one
# `engine-node` library test on a dev node, through the signed order route and the account and house reads. The test
# runs on deterministic time with isolated temporary state.
#
# The test checks these results:
#   1. A fresh wallet trades at the best price only up to a quarter of the first band of BTC-USD.
#   2. Churn that is closed within 60 s counts as no volume, and a round trip counts as none either.
#   3. An opening that crosses midnight counts on the day on which it matures.
#   4. Pending volume grants nothing.
#   5. Counted volume of $500,000 on each of two days reaches tier 1, whose first band ends at $1 million.
#   6. The public log replays to the same state, and a restart recovers that state.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::volume_tiers::dev_scenario_counted_volume_earns_a_tier_and_more_size_at_the_best_price
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

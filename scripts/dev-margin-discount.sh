#!/usr/bin/env bash
# The margin discount per volume tier, from protocol V106, on a dev node through the signed order route and the
# account read, on deterministic time with isolated temporary state: a fresh wallet holding $10,000 opens a $198k
# BTC-USD short at the market's own 1% band; at tier 1 the same short needs 0.9% and an order is refused at 0.9%
# of the position it would make, at tier 2 0.8% and at tier 3 0.7%, the account read gives each tier's leverage,
# and BTC rising closes the short out where its equity falls below half of the market's 1%, not of the discounted
# 0.7%; the public log replays to the same state, and a restart recovers it. The node's tier table is dev's, which
# names discounts of 10%, 20% and 30% as test fixtures, with thresholds a few fills reach in a day.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::margin_discount::dev_scenario_a_tiers_margin_discount_raises_leverage_and_not_the_close_out_level
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# This script runs the dev scenario for the margin discount of each volume tier, which applies in protocol version
# `V106` and later. The scenario runs on a dev node through the signed order route and the account read. It uses
# deterministic time and isolated temporary state.
#
# A fresh wallet holding $10,000 opens a $198k BTC-USD short. At tier 0 the short needs the market's own margin band
# of 1%. The scenario checks that:
#   1. At tier 1 the same short needs 0.9% of the position. At tier 2 it needs 0.8%, and at tier 3 it needs 0.7%. An
#      order is rejected when the account's equity is below that rate of the position that the order would make.
#   2. The account read gives the leverage of each tier.
#   3. When BTC rises, the short is closed out where its equity falls below half of the market's 1%. The threshold is
#      not half of the discounted 0.7%.
#   4. The public log replays to the same state, and a restart recovers it.
#
# The node's tier table is the dev table. It sets discounts of 10%, 20% and 30% as test fixtures, with thresholds
# that a few fills reach in a day.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::margin_discount::dev_scenario_a_tiers_margin_discount_raises_leverage_and_not_the_close_out_level
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# Runs the earned leverage dev scenario, in protocol version `V64` and later.
#
# The scenario runs on a dev node through the signed order and withdrawal routes and the account read, on
# deterministic time with isolated temporary state. The node's tier table is the dev table, with the production
# genesis's margin floors and with thresholds that a few fills reach in a day. The scenario checks these outcomes:
#   - A fresh wallet that holds $10,000 cannot open a BTC-USD short at 25x, because tier 0's 5% margin floor does not
#     allow it. The wallet opens the short at 19.8x.
#   - At tier 1 the wallet opens at 50x. At tier 2 it opens at about 100x, which is BTC's own 1% margin.
#   - Thirty days later the wallet's tier falls, and the short stays open. A withdrawal stops at the new initial
#     requirement. When BTC rises, the close-out happens only at the market's bands.
#   - The public log replays to the same state, and a restart recovers that state.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::earned_leverage::dev_scenario_a_tiers_margin_floor_caps_leverage_and_withdrawals
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

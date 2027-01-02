#!/usr/bin/env bash
# This script is the dev scenario of the request and order limits of volume tiers, which apply in protocol version `V66`
# and later. It runs one `engine-node` library test on a dev node, through the signed order route and the account
# read, on deterministic time and with isolated temporary state.
#
# The node's tier table is the dev table with the limits of the production genesis. Its thresholds are low enough
# that a few fills reach them in a day. The test checks these results:
#   1. A fresh wallet rests 25 orders, and the 26th order is rejected with a reason that names tier 0.
#   2. The wallet's next request, and the ten signed orders after it, get a 429 answer that names tier 0's rate of
#      2 requests a second.
#   3. A wallet that has reached tier 2 sends the same requests, and they are accepted. The wallet rests 30 orders.
#   4. Thirty days later the tier of the tier 2 wallet falls. Its 30 orders stay, and a new order is rejected at tier 0's
#      limit of 25.
#   5. The public log replays to the same state, and a restart recovers that state.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::tier_limits::dev_scenario_a_tiers_limits_cap_resting_orders_and_requests
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

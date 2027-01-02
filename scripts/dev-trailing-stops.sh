#!/usr/bin/env bash
# This script is the dev scenario of trailing stops, which apply in protocol version `V96` and later. It runs one
# `engine-node` library test on a dev node. The test uses the signed order and levels routes, the account read, the
# history, a replay of the public log and a restart. It runs on deterministic time with isolated temporary state. The
# index of BTC-USD starts at 100,000.
#
# The test checks these results:
#   1. A long position opens with a trail of 100 bps. A trail below BTC's minimum distance of 30 bps is rejected. A
#      trail whose first stop is inside that distance is also rejected.
#   2. The stop follows the index up to 101,000 and then 102,000. It holds when the index falls back.
#   3. A price whose closing price reaches the stop fills the whole position at that closing price.
#   4. A resting buy limit order names a trail, and the trail attaches when the order fills. A trail can be moved by
#      a request. Naming the same trail again keeps it, and a stop loss replaces it.
#   5. A replay of the public log and a restarted node report the same stops. A stop that the restart recovered
#      follows a new high and then fires.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::trailing_scenario::dev_scenario_trailing_stops_follow_the_index_and_close_at_the_closing_price
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# Runs the take-profit and stop-loss level scenario on a dev node. This feature exists in protocol version `V79` and
# later.
#
# The scenario uses the signed order, levels, cancel-all and withdrawal routes, the account and market endpoints, the
# history and the operator's stress floor over TLS. It runs on deterministic time with isolated temporary state.
# BTC-USD's index starts at 100,000. The node's tier table is the dev table with the resting-order limits of the
# production genesis. The scenario checks the following:
#
# 1. A long opens with both levels named. A stop loss that is inside BTC's minimum distance of 30 bp from the closing
#    price, or above the closing price, is rejected as `level_too_close`.
# 2. The levels stay through adding to the position, a partial close and Cancel all.
# 3. One price far below the stop loss fills the whole position at its closing price.
# 4. A stop loss just inside the band fires on a raised stress floor, with the index unchanged.
# 5. A take profit fills at its level or better once the closing price reaches the level.
# 6. The levels of a resting buy limit attach to its long.
# 7. A stop loss above the close-out level fills with no close-out.
# 8. A reversal and a close-out each remove the levels, and each names why.
# 9. The levels of a tier-0 wallet take its 25th order slot. The 26th is rejected and names tier 0.
# 10. A WTI stop loss fills at the first price after the weekend reopening.
# 11. The history lists the levels by kind. The replay of the public log, and a restart, report the same levels.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::dev_scenario_levels_close_a_whole_position_at_its_closing_price_and_follow_it
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

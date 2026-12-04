#!/usr/bin/env bash
# Knock-outs, from protocol V103, on a dev node through the signed order and levels routes, the preview, the
# account, market and house reads and the public log's replay, on deterministic time with isolated temporary
# state and BTC-USD's index starting at 100,000: the dev genesis lists BTC-USD-BULL and BTC-USD-BEAR beside it,
# and the three marks are equal at every stamp; a buy of the bull at a level of 98,000 previewed and bought, its
# 49 USD premium and its margin, what the position can lose, held back from free margin, and a bear bought
# at 102,000 and seen as a positive position; a level inside the minimum distance, a limit order, an add at
# another level, a sell with nothing to reduce and an ordinary stop loss each refused naming why; a take profit set
# and a change of the level refused; a sale of half releasing half of what was held; a price at 110,000 filling the
# bear at its level with no spread and the premium charged, and one at 90,000 filling the bull at its level through
# the gap; and the public log's replay and a restart reporting the same accounts. The dev genesis's knock-out
# terms are labelled fixtures.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::knock_outs::dev_scenario_knock_outs_fill_at_their_level_charge_their_premium_and_release_what_a_sale_closes
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

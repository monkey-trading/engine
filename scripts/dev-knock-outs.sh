#!/usr/bin/env bash
# This script runs the dev scenario for knock-outs, which apply in protocol version `V103` and later. The scenario
# runs on a dev node through the signed order and levels routes, the preview, the account, market and house reads,
# and the public log's replay. It uses deterministic time and isolated temporary state. BTC-USD's index starts at
# 100,000.
#
# The dev genesis lists BTC-USD-BULL and BTC-USD-BEAR beside BTC-USD. The dev genesis's knock-out terms are labelled
# fixtures. The scenario checks that:
#   1. The three markets' marks are equal at every timestamp.
#   2. A buy of the bull at a level of 98,000 is previewed and then bought. Its premium of 49 USD and its margin are
#      held back from free margin. The margin is the most that the position can lose.
#   3. A buy of the bear at a level of 102,000 is bought, and the account read shows it as a positive position.
#   4. Each of these orders is rejected with a reason that names the cause:
#      - a level inside the minimum distance;
#      - a limit order;
#      - an add at another level;
#      - a sell with nothing to reduce;
#      - an ordinary stop loss.
#   5. A take profit can be set, and a change of the level is rejected.
#   6. A sale of half a position releases half of what was held back.
#   7. A price of 110,000 fills the bear at its level with no spread, and charges the premium.
#   8. A price of 90,000 fills the bull at its level through the gap.
#   9. The public log's replay reaches the same accounts, and a restarted node recovers the same state root.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::knock_outs::dev_scenario_knock_outs_fill_at_their_level_charge_their_premium_and_release_what_a_sale_closes
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

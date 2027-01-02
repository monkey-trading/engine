#!/usr/bin/env bash
# Runs the guaranteed stops dev scenario, in protocol version `V97` and later, with the stops' distances in `V102` and
# later.
#
# The scenario runs on a dev node through the signed order and levels routes, the account, market and house reads,
# and the public log's replay. It uses deterministic time and isolated temporary state, and BTC-USD's index starts at
# 100,000. The dev genesis's guaranteed-stop values are labelled fixtures. The scenario checks these outcomes:
#   - A long position with a guaranteed stop at 98,000 sits beside a long position with an ordinary stop. The
#     guaranteed stop's premium of 49 USD is held back from the account's free margin and counts in its initial
#     requirement.
#   - A stop inside the 100 bp minimum distance is rejected, and so is a guaranteed stop on a limit order. Each
#     rejection names its reason.
#   - One price at 90,000 fills the ordinary stop at its closing price, 89,982. It fills the guaranteed stop at its
#     level with no spread. The account pays the premium, and the house takes the 8,018 USD between the two fills.
#   - A guaranteed stop that is removed pays nothing and releases its premium.
#   - A WTI guaranteed stop over the weekend closure cannot be moved nearer while the market is shut. It
#     can move further away, and it fills at its level at the first price after the reopening.
#   - A stop 40% below BTC's closing price is rejected, and the rejection names BTC's 3,000 bp maximum distance. A
#     stop 25% below is set.
#   - A 4.5% fast move takes BTC to stress level 2. A stop inside 15 times BTC's 100 bp minimum distance is then
#     rejected, and the rejection names 1,500 bp. A stop 16% below is set. A stop that was set before the level rose
#     is inside that distance after the rise, and it still fills at its level.
#   - A guaranteed stop in ETH-USD has a premium that rises with its distance. The fixture raises the premium by
#     0.1 bp for each bp beyond the minimum distance. The premium is about 45 bp at 5% away, and about 7 bp near the
#     minimum.
#   - The house state shows the worst-case shortfall. The public log's replay reports the same accounts, and a
#     restarted node recovers the same state root.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::guaranteed_stops::dev_scenario_guaranteed_stops_fill_at_their_level_through_a_gap_and_charge_a_premium
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

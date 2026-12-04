#!/usr/bin/env bash
# Guaranteed stops, from protocol V97, and their distances, from V102, on a dev node through the signed order
# and levels routes, the account, market and house reads and the public log's replay, on deterministic time with isolated
# temporary state and BTC-USD's index starting at 100,000: a long with a guaranteed stop at 98,000 beside
# one with an ordinary stop, the guaranteed one's 49 USD premium held back from its free margin and
# counted in its initial requirement; a stop inside the 100 bp minimum distance and a guaranteed stop on
# a limit order refused naming why; one price at 90,000 filling the ordinary stop at its closing price,
# 89,982, and the guaranteed one at its level with no spread, the account paying the premium and the house
# taking the 8,018 USD between the two; a guaranteed stop removed paying nothing and releasing its
# premium; a WTI guaranteed stop over the weekend closure that cannot be set again or moved nearer while
# the market is shut, moves further away, and fills at its level at the first price after the
# reopening; a stop 40% below BTC's closing price refused naming BTC's 3,000 bp maximum distance and one 25%
# below set; at stress level 2, which a 4.5% fast move brings, a stop inside 15 times BTC's 100 bp minimum
# distance refused naming 1,500 bp and one 16% below set, and a stop set before the level rose, inside that
# distance now, still filling at its level; a guaranteed stop in ETH-USD, whose fixture raises the premium
# 0.1 bp for each bp beyond the minimum distance, paying about 45 bp at 5% away and about 7 bp near the
# minimum; and the house state's worst-case shortfall, the public log's
# replay and a restart reporting the same accounts. The dev genesis's guaranteed-stop values are labelled
# fixtures.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::guaranteed_stops::dev_scenario_guaranteed_stops_fill_at_their_level_through_a_gap_and_charge_a_premium
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

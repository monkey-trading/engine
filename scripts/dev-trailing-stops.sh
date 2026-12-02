#!/usr/bin/env bash
# Trailing stops, from protocol V96, on a dev node through the signed order and levels routes, the account
# read, the history, the public log's replay and a restart, on deterministic time with isolated temporary
# state and BTC-USD's index starting at 100,000: a long opened naming a trail of 100 bps, and a trail under
# BTC's 30 bp minimum distance or one whose first stop is inside it refused; the stop following the index to
# 101,000 and 102,000 and holding on a pullback; one price whose closing price reaches the stop filling the
# whole position at that closing price; a resting buy limit's trail attaching at its fill; a trail moved by
# request, kept when named again and replaced by a stop loss; and the public log's replay and a restarted
# node reporting the same stops, with a stop recovered by the restart following a new high and firing.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::trailing_scenario::dev_scenario_trailing_stops_follow_the_index_and_close_at_the_closing_price
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

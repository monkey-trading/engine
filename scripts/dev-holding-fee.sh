#!/usr/bin/env bash
# The holding-time profit fee, from protocol V55, on a dev node through the signed order and admin
# routes, the admin route over TLS, and the account and house reads, on deterministic time with
# isolated temporary state: a BTC long's closes pay the curve's fee at the hold the clock gives on
# their realised gain after the spread. The scenario closes one part of the long 5 s after the long
# opens, and another part 60 s after the long opens. The scenario adds to the long 10 minutes after
# the long opens. The long's opening time moves to the average of its old opening time and the time of
# the addition, weighted by size. The scenario closes the rest in two parts, 20 minutes and 45 minutes
# after the long first opened. Each part pays the curve's rate at its holding time, counted from the
# opening time that applies when the part closes. Reversing a position restarts its opening time. An
# account that has a winning BTC long and a losing ETH long is closed out of both when ETH falls. The
# BTC position pays the fee at its holding time of 5 s. At that holding time, the fee is the whole
# profit. The losing ETH position pays no fee. A profit fee cut below launch is refused, a noticed
# raise applies from its time, from V57 an add to a position held a day after a noticed extension of
# the curve to 30 minutes closes at the launch curve's 15-minute clamp, and the public log replays to
# the same state, which a restart recovers.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::holding_fee::dev_scenario_a_gain_pays_the_fee_its_hold_gives_and_the_fee_moves_only_up
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

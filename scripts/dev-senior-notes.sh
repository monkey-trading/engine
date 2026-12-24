#!/usr/bin/env bash
# Senior notes, from protocol V95, on a dev node through the signed notes routes, the notes read and the account
# read, on deterministic time with isolated temporary state: the operator's and the node's own change of terms is
# refused, and a vote opening the notes at k = 3 applies seven days after it is logged; below the liquidity floor only
# donated capital counts, and a donation takes the junior equity to the floor, an LP subscribes and a subscription past
# k is refused;
# an epoch close accrues the LP's coupon before it measures the excess the stakers share; a trader's win larger than
# the junior equity writes the notes down; a redemption is paid after its 28-day notice at a note's value then; and
# the public log replays to the same notes and root, and `engine replay --micro-steps` runs every command again unit by
# unit, each accrual one holding a unit, to its events, digest and roots.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::senior_notes::dev_scenario_senior_notes_open_by_vote_accrue_ahead_of_stakers_write_down_and_redeem
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

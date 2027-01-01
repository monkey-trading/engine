#!/usr/bin/env bash
# Runs the senior notes dev scenario, in protocol version `V95` and later, on a dev node.
#
# The scenario uses the signed notes routes, the notes endpoint and the account endpoint, on deterministic time
# with isolated temporary state. It checks the following:
#   - The operator's own change of terms and the node's own change of terms are rejected.
#   - A vote opens the notes at k = 3, and the vote applies seven days after it is logged.
#   - Below the liquidity floor, only donated capital counts. A donation takes the junior equity to the floor.
#     An LP subscribes, and a subscription past k is rejected.
#   - An epoch close accrues the LP's coupon before it measures the excess that the stakers share.
#   - A trader's profit that is larger than the junior equity writes the notes down.
#   - A redemption is paid after its 28-day notice, at the note's value at that time.
#   - The public log replays to the same notes and the same root. `engine replay --micro-steps` runs every
#     command again unit by unit, with each accrual as one holding a unit, to its events, digest and roots.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::senior_notes::dev_scenario_senior_notes_open_by_vote_accrue_ahead_of_stakers_write_down_and_redeem
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Fails the script when the test was renamed or moved. A filter that matches no test
# would otherwise run nothing and pass.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

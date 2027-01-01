#!/usr/bin/env bash
# This script runs the dev scenario for a new member's start from a daily snapshot. The scenario runs on
# deterministic time with isolated temporary state. It checks that:
#   1. A node that writes launch flow on a small book across a UTC midnight has a signed snapshot at its first
#      checkpoint and another at its first checkpoint past midnight. Each snapshot carries the replay state.
#   2. A member with an empty copy backfills the node's archive over HTTP, and fetches the newest snapshot that its
#      copy holds. The member builds its replica from that snapshot with no whole replay. The replica equals what a
#      whole replay of the copy gives.
#   3. The member takes the node's turn through the tail handover, and timestamps its first command.
#   4. When the turns of the in-office member began at midnight, the member takes the snapshot from before those
#      turns.
#   5. A snapshot whose state its signer did not vouch for is passed over, with Warning `snapshot_start_refused`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=sequencer::recovery_scale::member_snapshot::dev_scenario_member_snapshot_start
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

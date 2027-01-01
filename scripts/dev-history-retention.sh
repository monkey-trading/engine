#!/usr/bin/env bash
# Runs the dev scenario of the account history index and its retention, on deterministic time with isolated
# temporary state.
#
# A node with `[snapshots]` and a ten-minute `history.retention` takes deposits for six retentions. Two recovery caches
# pin its recent versions, in the way that a node's caches do. Once the index's first events expire, the index's file
# stops growing while the log keeps growing. Every page states where its history begins, and holds every logged event
# from that point on.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=node::paired_tests::retention::dev_scenario_history_retention
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

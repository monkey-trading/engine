#!/usr/bin/env bash
# Runs the daily snapshots dev scenario, on deterministic time with isolated temporary state.
#
# A node writes launch flow on a small book across a UTC midnight. It publishes a snapshot at its first checkpoint and
# another at its first checkpoint past midnight. The scenario checks these outcomes:
#   - The log replays in three ranges from the snapshots, two ranges at once. The result equals what the whole log
#     replays to, under a pinned signer and under an attested signer.
#   - A snapshot past the log's last checkpoint starts no range. A snapshot of a checkpoint that the log does not
#     hold also starts no range.
#   - A snapshot whose index of resting orders lost an order replays the same.
#   - A snapshot whose balance the log's signed root does not vouch for is rejected.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=sequencer::recovery_scale::daily::dev_scenario_daily_snapshots
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# The watcher's late start, which `scripts/dev-watch.sh` runs after its Anvil legs: a dev node uploads its ranges and
# checkpoint tails to a loopback stand-in for the archive's bucket while a stand-in vault takes its checkpoints; a
# false checkpoint is posted, the vault accepts it and the node stops; a watcher started with nothing kept reads the
# bucket alone, through the newest checkpoint of the node's that it holds, matches it, and finds the false checkpoint
# names commands nobody serves, which is `watch_log_missing`.
# Passes with `PASS: a late watcher reads the bucket alone ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=watch::tests::late::dev_scenario_watch_late_start
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

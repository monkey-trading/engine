#!/usr/bin/env bash
# This script is the late-start leg of the watcher scenario. `scripts/dev-watch.sh` runs it after its Anvil legs. It
# runs one `engine-node` library test on an in-process stand-in for the archive's bucket.
#
# In the test, a dev node uploads its ranges and the tails of its checkpoints to a loopback stand-in for the bucket.
# A stand-in vault takes the node's checkpoints. The test posts a false checkpoint, the vault accepts it, and the node
# stops. A watcher then starts with nothing kept and reads the bucket alone. The watcher reads through the newest
# checkpoint of the node that the bucket holds, and it matches that checkpoint. The false checkpoint covers commands
# that nobody serves, so the watcher raises `watch_log_missing`.
#
# The script ends with `PASS: a late watcher reads the bucket alone ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=watch::tests::late::dev_scenario_watch_late_start
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# This script is the dev scenario of the disk alerts. It runs one `engine-node` library test on real files and a real
# volume, in a temporary directory that the test creates and removes.
#
# The test writes the six stores of a node. It then runs the disk watcher against them with a free-share threshold
# above the volume's free space. The test checks four results:
#   1. The watcher raises `disk_space_low` and names the volume.
#   2. The stores' sizes and the volume's space are exported as metrics.
#   3. A store whose directory stops listing raises `storage_unreadable`.
#   4. The alert resolves once the directory lists again.
#
# The module's unit tests cover the arithmetic of the thresholds, the projection of the time to fill, and the
# metrics. This script needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=storage::tests::scenario::dev_scenario_a_volume_past_its_threshold_alerts_and_an_unreadable_store_pages_and_resolves
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

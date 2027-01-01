#!/usr/bin/env bash
# This script runs the dev scenario for the log's local window on the host. The scenario runs on accelerated
# sequencer time, with isolated temporary state and a loopback stand-in for the archive's bucket.
#
# A dev node runs with a window of six hours, which only a development build accepts. The node writes days of flow,
# and a daily snapshot at the first checkpoint of each UTC day. The scenario checks that:
#   1. The node keeps on its host the window and no more than a day past it, however long it runs.
#   2. While the bucket is down, nothing leaves the host and `archive_upload_lagging` fires. When the bucket is back,
#      the window advances.
#   3. When the host loses a segment before the bucket holds it, the node pages Critical `log_segment_missing`. The
#      alert lasts until a member's copy uploads the segment's ranges. The node then puts the segment back from them.
#   4. The node starts from the newest daily snapshot without the segments before it. A member that backfills an
#      empty copy from the node's archive does the same.
#   5. `engine replay --log <the node's URL>` replays the whole log from genesis to the root of the node's last
#      checkpoint.
#
# The window's unit tests run beside the scenario. The scenario passes when it prints
# `PASS: the host keeps the window and the newest snapshot, ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=archive::window::scenario::dev_scenario_log_window
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --include-ignored --nocapture 2>&1) || {
  echo "$output"
  exit 1
}
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
output=$(cargo test -p engine-node --lib --locked archive::window 2>&1) || { echo "$output"; exit 1; }
grep -E '^test result' <<<"$output"

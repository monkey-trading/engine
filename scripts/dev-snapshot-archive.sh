#!/usr/bin/env bash
# Runs the dev scenario of the daily snapshots' archive, on deterministic time with isolated temporary state.
#
# A loopback stand-in for the bucket, behind TLS from a test CA, checks the signature of each upload. The first
# test of the list runs this scenario:
#   1. A node writes launch flow on a small book across four UTC midnights. It publishes a daily snapshot for
#      each simulated day, and its uploader puts each snapshot into the bucket as it is published and reads
#      it back.
#   2. The snapshots that are more than the window of 36 hours older than the newest leave the host, except the
#      newest of them. The manifest still lists them, and `GET /v1/archive/snapshots/<file>` answers 308 to
#      the bucket's object.
#   3. `engine replay --snapshots <the node's URL>` downloads every listed snapshot. It takes those gone from
#      the host from the bucket. It replays the log in ranges to the state that the whole log replays to.
#   4. A member's snapshot start takes a snapshot that the node no longer holds from the bucket.
#   5. A bucket object whose bytes are altered is rejected by the replay and by the member's start.
# The remaining tests of the list cover the uploader, the archive and the readers:
#   - a snapshot never leaves the host before the bucket confirms it;
#   - a mismatch or a damaged file stays on the host;
#   - the lag alert fires;
#   - a redirect is followed only to the reader's own bucket.
# The script passes with `PASS: every daily snapshot is in the bucket, and the host keeps the window's`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export CARGO_INCREMENTAL=0
tests=(
  sequencer::recovery_scale::snapshot_archive::dev_scenario_snapshot_archive
  daily_snapshots::upload::tests::a_snapshot_leaves_the_host_once_confirmed_and_older_than_the_window_but_the_newest_before_it
  daily_snapshots::upload::tests::an_object_that_reads_back_otherwise_keeps_the_hosts_copy
  daily_snapshots::upload::tests::a_file_that_differs_from_its_listing_creates_no_object
  daily_snapshots::upload::tests::a_snapshot_waiting_past_the_lag_alert_is_paged_apart_from_the_logs_ranges
  daily_snapshots::fetch::tests::a_snapshot_the_node_redirects_is_read_from_the_bucket
  api::archive_tests::a_listed_snapshot_the_host_no_longer_holds_redirects_to_its_object
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --include-ignored --nocapture 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # Fails the script when the test was renamed or moved. A filter that matches no test
  # would otherwise run nothing and pass.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

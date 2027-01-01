#!/usr/bin/env bash
# Runs the soak dev scenario: the node load scenario (`dev-load.sh`), run for hours at ten times launch flow.
#
# The node runs the launch configuration's storage. The run includes the faults and the restarts described
# below.
#
#   ./scripts/dev-soak.sh [hours]               8 hours unless given
#   ./scripts/dev-soak.sh --rotation [hours]    the rotation leg instead, 2 hours unless given
#
# Run it by hand before each release. Use a quiet window, run it under `nice`, and never run it at 100,000
# accounts on a machine that is also doing other work. Keep the report for the release notes, as
# `ops/runbooks/deploy-and-rollback.md` describes:
#   SOAK_DIR=<a directory on a disk with room> nice ./scripts/dev-soak.sh 2>&1 | tee soak-report.txt
# Set SOAK_DIR. The log of a full run is large (see the `disk_bytes` lines of the report). Without SOAK_DIR,
# the run writes under the temporary directory and removes the data afterwards. With SOAK_DIR, the data stays.
# Delete it by its exact path once the report is saved. SOAK_LOG_DIR=<a directory on another volume> puts the
# log in its `log` directory, apart from the caches and the history index of SOAK_DIR. A node whose log has a
# disk of its own is laid out in the same way.
#
# The load
#
# The run is the load scenario's. The launch book of LOAD_ACCOUNTS accounts, 100000 by default, uses the 34
# markets of the production genesis. One process takes the book over with a node. The node's feeds read loopback
# stand-ins. A load generator in a second process drives the node through its TLS API and stream.
# LOAD_TRADERS, LOAD_SUBSCRIBERS, LOAD_CRYPTO_RATE, LOAD_RWA_MOVES and LOAD_SOURCE_DELAY_MS size the load as
# they do in that scenario.
#
# The storage
#
# SOAK_STORAGE is 1 unless it is set to 0. With SOAK_STORAGE=1, the node runs the launch configuration's
# storage. That storage has `[daily_snapshots]` and `[archive]` with a `local_window`, and it has no
# `[snapshots]`, because the log's window cannot run beside `[snapshots]`. It also has the unpaired history
# index that the release configuration runs beside the window. The index's retention is SOAK_DAY_MINUTES / 2 in
# place of 30 days.
# - The log's ranges, the tails of its checkpoints and each daily snapshot go to a loopback stand-in for the
#   bucket. The stand-in is held in the memory of this process, which the memory limit allows for. It sits
#   below a stand-in vault that finalizes each checkpoint 20 s after the node reports it final.
# - The log's local window removes the segments that the bucket holds, that are older than a day, and that the
#   newest daily snapshots do not need. The snapshots' window removes the host's snapshots that are older than
#   a day and a half.
# - A restart goes on from the newest daily snapshot and the log after it. The log before the snapshot may
#   therefore be off the host. After the run, the segments that are off the host are read back from the bucket
#   (`archive::restore_whole`), and then the whole log replays from the book.
#
# A daily snapshot is taken at the first checkpoint of each day of sequenced time, and the windows count in
# days. In eight hours the real clock crosses at most one UTC midnight, which prunes nothing. The day is
# therefore SOAK_DAY_MINUTES, which is twice the report interval. It is 120 minutes in a full run, which gives
# four snapshots. Only a test build has the setting that counts it (`daily_snapshots::shorten_day`).
# SOAK_DAY_MINUTES=1440 keeps the UTC day. A run of under three days then has pruned nothing, and the run is
# not judged on pruning.
#
# Each interval's report names the following:
#   - what the bucket holds, which is its ranges, tails and snapshots and their bytes;
#   - what the host has let go, which is segments of the log and snapshots;
#   - the bytes that the log and the snapshots hold on the host.
# An interval fails when the bucket falls more than six ranges behind or a storage task ends. The run fails in
# these cases:
#   - the run was a day long and the bucket holds no range or snapshot;
#   - the run was three days long and nothing left the host;
#   - none of its restarts from the third day on found the log's older segments off the host.
# The alerts of the archive and of the snapshots fail an interval as any alert does.
#
# The history index takes every command beside the log's syncs. It is on the volume of SOAK_DIR unless
# SOAK_LOG_DIR names another volume. Leave SOAK_LOG_DIR unset to measure the syncs against the index's writes.
# Each interval reports the index's bytes (`history_index`, and `disk_bytes ... history_index=`) and how many
# commands it is behind the log. An interval fails when the index stops or is more than 50,000 commands behind.
# Each start prints the `history_start` at which the index opens (`SOAK history index opened`). That is the seq
# from which the log's window holds segments for the index. Each start also prints `window_probe`, which gives
# the floors that the window reads.
#
# The storage runs at a test build's timings. The window passes and the uploaders poll every 20 ms.
# SOAK_STORAGE=0 runs the node as one with `[snapshots]`, which runs no window. It takes a recovery cache every
# SOAK_SNAPSHOT_SECS (300) of sequenced time, has its paired index, and restarts from the newest cache.
#
# The run
#
# The run lasts SOAK_HOURS (8) at SOAK_MULTIPLE (10) times launch flow. It is split into intervals of
# SOAK_REPORT_MINUTES (60), and each interval is judged in windows of SOAK_WINDOW_SECS (120).
# - Every SOAK_FAULT_MINUTES (20), one fault is injected, in turn. The faults are a stalled venue, a dropped
#   venue, a slow link, a quiet product, both venues down, and trusted time down.
# - Every SOAK_RESTART_HOURS (2, or 0 for none), the node stops and starts again from its newest daily
#   snapshot, or from its newest cache with SOAK_STORAGE=0. It uses the same API address, and the generator's
#   clients reconnect. The restarts alternate between a drain and a crash. A drain ends with a final
#   checkpoint, so its newest cache (with SOAK_STORAGE=0) is that checkpoint. In a crash, the node is dropped
#   with no drain and no final checkpoint, so the start replays the log past its newest cache or its newest
#   daily snapshot.
# - SOAK_SHORT=1, which CI sets, is for a run that tests the harness. Its events come too close together to
#   leave a quiet window, and its intervals are too short for memory to settle, so neither fails an interval.
# - SOAK_KNOWN_ALERTS=<names> lists the alerts that the run is told to expect whatever it does, each a known
#   issue. An alert that is not in the list fails an interval, unless an event that explains its name was
#   under way.
#
# The report
#
# After each interval, the run prints the load scenario's figures and then a `SOAK` report. The report gives:
#   - the windows judged against the launch bar of the load scenario, with the windows that a fault, a restart
#     or the start excuses shown apart;
#   - memory, against the first interval's. That is the physical footprint on macOS, which counts compressed
#     pages, and resident memory elsewhere. The report names the measure. The allowed growth is that of the
#     newest cache, which is the newest daily snapshot's size with the storage on, and the state's size sets
#     it. The allowed growth also includes the stand-in bucket's bytes;
#   - the bytes that the log and the caches, with their history index, or the daily snapshots, hold on disk,
#     and the log's growth for each command;
#   - the lag of the stats worker;
#   - the recovery from each fault and each restart;
#   - the alerts that no event excused.
# The run passes when three things hold. Every interval passes (`verdict PASS`). Every market is priced again
# within the deadlines of the faults after each fault. At the end, the log replays to its roots from the
# rebuilt book.
#
# The run does not exercise the marks cache or the alert outbox, so the report has no figure for their disk.
#
# What a full run needs
#
# These figures are extrapolated from nine minutes at 10,000 accounts. They have not been measured at 100,000.
# - Disk: the log grows about 2 KB for each command, at about 100 commands a second. Over 8 hours that is 5 to
#   10 GB. The caches and the history index grew about 12 KB for each command, so they need about 40 GB more.
#   Each cache is ten times larger at 100,000 accounts. Give SOAK_DIR 80 GB free, and watch the `disk_bytes`
#   lines of the report. Stop the run if the index outgrows that.
# - Memory: about 150 MiB resident at 10,000 accounts, with a peak near 450 MiB at a restart. That is about
#   1.5 GiB at 100,000 accounts and 3 to 4 GiB at a restart, with the generator's process beside it.
# - With the storage on, which is the default, the disk holds the log less what the windows remove, and the
#   daily snapshots. Each snapshot is about 30 MB at 10,000 accounts, so about 300 MB at 100,000. The disk
#   holds a day and a half of them. This process holds the stand-in bucket in memory. The bucket holds the log's
#   ranges, which are about a sixth of the log's bytes. It holds the daily snapshots, four in eight hours, so
#   about 1.3 GB at 100,000 accounts. It also holds the tails of the checkpoints that the vault has not
#   finalized, which the stand-in drops once the vault has finalized them, as a bucket's lifecycle rule would.
#   Add about 2 GiB of memory.
# - Time: the book takes minutes to build. Then the run lasts SOAK_HOURS. Then the whole log replays from the
#   book.
#
# The rotation leg
#
# The rotation leg runs `dev-short-turns.sh` again and again for the hours. Each pass uses three members on
# development-only five-minute turns. Real nodes on Anvil hand the keys over at each boundary. A member is
# promoted past a killed incumbent, and each pass's log is replayed across the change of signer. A pass takes
# about twenty minutes. The nodes start from genesis and price one market from a loopback stand-in. The leg
# therefore carries no load from the generator, because a node started as a process cannot take over the
# in-process launch book. The leg needs Anvil, Forge and installed Soldeer dependencies.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
rotation=0
hours=
for arg in "$@"; do
  case "$arg" in
    --rotation) rotation=1 ;;
    -*) echo "usage: $0 [--rotation] [hours]" >&2; exit 2 ;;
    *) hours="$arg" ;;
  esac
done
if [[ "$rotation" == 1 ]]; then
  # Each pass runs the whole scenario on a fresh Anvil chain. A pass that fails ends the leg.
  awk -v hours="${hours:-2}" 'BEGIN { exit !(hours ~ /^[0-9.]+$/ && hours > 0) }' || {
    echo "the rotation leg's hours is a positive number, not '${hours:-2}'" >&2
    exit 2
  }
  end=$(( $(date +%s) + $(awk -v hours="${hours:-2}" 'BEGIN { printf "%d", hours * 3600 }') ))
  pass=0
  while (( $(date +%s) < end )); do
    pass=$(( pass + 1 ))
    echo "SOAK rotation pass $pass begins"
    "$root/scripts/dev-short-turns.sh"
    echo "SOAK rotation pass $pass passed"
  done
  (( pass > 0 )) || { echo "the rotation leg ran no pass" >&2; exit 1; }
  echo "SOAK rotation: $pass passes in ${hours:-2} hours, each handing the keys over at every boundary"
  exit 0
fi
if [[ -n "$hours" ]]; then
  export SOAK_HOURS="$hours"
fi
test=load_scenario::soak::dev_scenario_soak
cargo_test=(cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" -- --ignored --exact)
# Fails the script when the test was renamed or moved. A filter that matches no test would otherwise run
# nothing and pass. The whole list is read before it is matched. Otherwise `grep -q` would close the pipe at
# its first match, and the list's writer would fail under pipefail.
listed="$(CARGO_INCREMENTAL=0 "${cargo_test[@]}" --list)"
grep -qx "$test: test" <<<"$listed" || {
  echo "the dev scenario test $test was not found" >&2
  exit 1
}
CARGO_INCREMENTAL=0 "${cargo_test[@]}" --nocapture

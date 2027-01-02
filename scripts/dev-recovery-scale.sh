#!/usr/bin/env bash
# Runs the recovery and handover dev scenario at scale, as an ignored test of `engine-node`.
#
# The test writes a long log of launch flow through a node's sequencer on the launch book of 100,000 accounts,
# which uses the 34 markets of the production genesis. The log holds 30 days of launch flow, then 3 days of
# ten times that flow. The sequencer's timestamps are accelerated. Each market is priced at its live rate
# while its venue is open, and each trader orders only in open markets. The test then times each way that a
# node comes back on the log.
#
# The node pairs recovery caches as a node with `[snapshots]` does. It takes a capture every five minutes of
# sequenced time, and one cache five minutes of flow before a hard stop. On that log the test measures:
#   - `engine replay`'s replay;
#   - a restart from the cache to its first command, through the node's own recovery and start checks, with the
#     log head posted an hour before the log's end;
#   - a node's recovery by full replay to its first command;
#   - a member's replica build and the history index's catch-up;
#   - tail handovers grown under launch flow to about each tail size, 1 MiB, 64 MiB and 512 MiB by default. A
#     tail is grown to at most 1 MiB under the handover's limit of 512 MiB, so the largest is 511 MiB. Each
#     handover ends with the member's start from its replica.
#
# The test prints each day's commands and bytes. It prints each capture's hold on the sequencer, against the
# 500 ms that one command may take. It prints the 30-day full replay, projected from the markets' calendars and
# the replay's rate over the launch flow, against 30 minutes. It prints the restart from the cache against
# 2 minutes, with its parts and the start's reads of the log outside the cache. It prints each switch against
# the daily rotation's 1 s, with whether a predecessor would admit its tail, and the largest tail whose switch
# fits.
#
# The test fails in these cases:
#   - a day of flow priced or filled nothing, or rejected over 1% of its requests;
#   - the flow closes no MONKEY emission period or staking epoch;
#   - a replay does not reach the log's roots;
#   - the restart does not resume from the cache;
#   - the history index does not take the log's last command;
#   - a handover does not take its tail.
#
# It needs only Cargo, and it writes private temporary data under TMPDIR. The log needs disk space of about the
# bytes a day that the test prints, times the days run.
#
# The environment sizes the run:
#   - RECOVERY_ACCOUNTS is the number of accounts, 100000 by default.
#   - RECOVERY_TRADERS is the number of traders, 2000 by default.
#   - RECOVERY_START_SECS is the start of the flow, 0 by default, which is the book's clock, Monday 15:00 UTC.
#   - RECOVERY_LAUNCH_SECS is the length of the launch flow in seconds, 2592000 by default.
#   - RECOVERY_TEN_TIMES_SECS is the length of the ten-times flow, by default a tenth of
#     RECOVERY_LAUNCH_SECS, which is 259200. RECOVERY_LAUNCH_SECS alone therefore sizes the log.
#   - RECOVERY_CAPTURE_SECS is the seconds between captures, 300 by default.
#   - RECOVERY_SUFFIX_SECS is the seconds of flow after the last cache, 300 by default.
#   - RECOVERY_TAILS is a comma-separated list of tail sizes in bytes, 1048576,67108864,536870912 by default.
#   - RECOVERY_REPLAY_WORKERS is the number of threads that check command seals ahead of each replay that
#     checks every seal, the node's included. It defaults to one per core.
# CI runs the test at 10,000 accounts and twenty-one minutes of flow across the US shares' close. The first
# emission period and the first staking epoch end within that flow.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
test=sequencer::recovery_scale::dev_scenario_recovery_scale
cargo_test=(cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" -- --ignored --exact)
# Fails the script when the test was renamed or moved. A filter that matches no test
# would otherwise run nothing and pass.
CARGO_INCREMENTAL=0 "${cargo_test[@]}" --list | grep -qx "$test: test" || {
  echo "the dev scenario test $test was not found" >&2
  exit 1
}
CARGO_INCREMENTAL=0 "${cargo_test[@]}" --nocapture

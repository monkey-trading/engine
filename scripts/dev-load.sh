#!/usr/bin/env bash
# This script runs the node load dev scenario. It measures the node against the launch bar, and fails when a
# measured leg breaks the bar. The scenario has these parts:
#   1. A node in one process takes over the launch book of 100k accounts on the production genesis's 34 markets. The
#      node's feeds read loopback stand-ins for every connection that the production template opens.
#   2. A load generator in a second process drives the node through its TLS API and WebSocket stream. It sends signed
#      market and limit orders, cancels, cancel-alls and close-alls from 2,000 traders under session keys. The orders
#      go through the API's trusted PROXY protocol peer. Every stream subscriber that the template allows connects,
#      and half of the subscribers are signed.
#   3. The scenario runs launch flow, and then ten times launch flow, for two minutes each.
#   4. With `--ramp`, a ramp then starts at twenty times launch flow and doubles each minute. It ends when every
#      budget has broken or the sequencer is saturated, and it prints the load at which each budget first broke.
#   5. The run's log then replays to its roots.
#
# Each leg prints these figures against the launch bar:
#   - order-to-fill and price-to-stamp latency, at p50, p99 and p999;
#   - the sequencer's batch time, its busy share and the stream lag;
#   - the process's CPU use and resident memory.
# Each window also prints these figures, where the host reports them:
#   - how long the host's tasks waited on storage and for a CPU, and the I/O that its disks completed;
#   - a storage probe's longest block, the median of its blocks, and how many of them were stalls. These figures
#     are reported only;
#   - the log's longest and median holds through those stalls, and its longest and median hold of any kind;
#   - the storage's pace, that is its wait for each I/O and the node's bytes for each command;
#   - the client's order median beside its bar;
#   - the generator's median time before each order's write;
#   - the node's own median for its filled market orders, and the client's median less the node's;
#   - the rule that explained each breach;
#   - whether the runner's own storage excuses the breach.
#
# The runner's storage excuses a window only when one of three rules explains each of the window's breaches.
#   1. Stall rule. The probe saw the storage stall on its own. That means a blocked write of at least 50 ms, with no
#      flush and with less than half the window's rate of I/O and bytes. The log's syncs through those stalls must
#      hold a command for at least 50 ms at the longest. The breach must then be one of these:
#      - an order-to-fill or stream-lag tail over its bar by no more than the longest hold;
#      - an order-to-fill median over its bar by no more than the median hold over the window, which is itself at
#        least the bar.
#   2. Sync rule. The node wrote no more than 3,700 bytes for each command in the window. The longest hold of any of
#      the log's syncs must be at least 50 ms. The breach must be an order-to-fill or stream-lag tail over its bar by
#      no more than that hold. For an order tail, the node's own tail must also stand within the bar and that hold.
#   3. Slow-pace rule. The window's disks waited 0.5 ms or more for each I/O, and the node wrote no more than 3,400
#      bytes for each command. The breach must then be an order-to-fill breach of one of these kinds:
#      - a median within its bar, the median hold of every sync and the generator's median lateness;
#      - a median whose node's own median stands within the bar and the median hold;
#      - a tail, in a window whose storage also stalled on its own, whose node's own tail stands within the bar and
#        the longest hold through the stalls.
#
# The scenario fails in two cases. In the first, either measured leg breaks the bar, with a loaded runner's
# tolerance, also in the windows that the storage does not excuse. In the second, the run did not measure what it
# claims. That covers a request that was rejected or unanswered. It also covers a subscriber that took no frame, lost
# its connection or had not taken the leg's last commands. It also covers a run with no fill or no timestamped price.
#
# The 5 ms order-to-fill p50 bar is held on CI's Linux runners. On macOS, each batch's sync is a full flush of about
# 3.5 ms, which puts a Mac's p50 near the bar.
#
# The script needs only Cargo. The venues and the screening source are loopback stand-ins, on free ports, with private
# temporary data. The screening source answers each call after the round trip of a remote source, which is
# `LOAD_SOURCE_DELAY_MS` (200 ms). The bar covers the market orders of traders that sent a screened request within the
# screening bound. The node keeps the decisions of those traders fresh. The scenario prints apart the orders of
# traders that wait for the source, or may wait for it, or queue behind another trader's wait on their client's one
# connection.
#
# These environment variables size the run:
#   - `LOAD_ACCOUNTS` (100000);
#   - `LOAD_TRADERS` (2000);
#   - `LOAD_SUBSCRIBERS` (256);
#   - `LOAD_LEG_SECS` (120);
#   - `LOAD_CRYPTO_RATE`, the price commands a second of every crypto market. By default it is each market's median
#     second in `dev-venue-load.sh --soak`. A run at `LOAD_CRYPTO_RATE=116` holds throughout. That rate is the busiest
#     second of BTC-USD;
#   - `LOAD_RWA_MOVES`, the mid moves a second of each other market on each of its connections, at most two on CME
#     Group's.
# CI runs the scenario at 10,000 accounts.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "${1:-}" == "--ramp" ]]; then
  export LOAD_RAMP=1
fi
test=load_scenario::dev_scenario_load
cargo_test=(cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" -- --ignored --exact)
# A renamed or moved test would otherwise pass by running nothing. The script reads the whole list before it
# matches the test's name. The reason is that `grep -q` closes the pipe at its first match, and that would make the
# list's writer fail under `pipefail`.
listed="$(CARGO_INCREMENTAL=0 "${cargo_test[@]}" --list)"
grep -qx "$test: test" <<<"$listed" || {
  echo "the dev scenario test $test was not found" >&2
  exit 1
}
# The build leaves its output in the page cache. On CI's runners the output is some 460 MB. The kernel writes it
# back once it is 30 seconds old (`vm.dirty_expire_centisecs`). On CI's book, that happened inside the first leg. The
# burst held the log's syncs, and every order that waited on one, for up to 250 ms. Writing the output back first
# leaves the legs to the node's own writes.
sync
CARGO_INCREMENTAL=0 "${cargo_test[@]}" --nocapture

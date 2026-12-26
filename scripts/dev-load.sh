#!/usr/bin/env bash
# The node load dev scenario: the launch book of 100k accounts on the production genesis's 34 markets
# taken over by a node in one process, its feeds reading loopback stand-ins for every connection the
# production template opens, driven through its TLS API and WebSocket stream by a load generator in a
# second process: signed market and limit orders, cancels, cancel-alls and close-alls from 2,000
# traders under session keys, through the API's trusted PROXY protocol peer, and every stream
# subscriber the template allows, half signed. It runs launch flow, then ten times it, two minutes
# each, and with --ramp a ramp from twenty times launch flow, doubling each minute, until every budget
# has broken or the sequencer is saturated, then prints the load at which each budget first broke.
# Each leg prints order-to-fill and price-to-stamp at p50, p99 and p999, the sequencer's
# batch time, stream lag, the sequencer's busy share, and the process's CPU and resident memory,
# against the launch bar, and, as each window does, how long the host's tasks waited on storage and for a
# CPU and the I/O its disks completed, where the host reports them; each window also prints a storage
# probe's longest block, the median of its blocks and how many were stalls (reported only), the log's
# longest and median holds through those stalls and its longest and median hold of any, the storage's pace
# (its wait for each I/O and the node's bytes for each command), the client's order median beside its bar,
# the generator's median times before each order's write, the node's own median for its filled market orders and the
# client's less the node's, the rule that explained each breach, and whether the runner's own storage
# excuses it: only holds of the log whose syncs ran through stalls the probe saw the storage make on its own
# count, they must reach 50 ms, and every breach is an order or stream tail over its bar by no more than
# their longest, or an order median over its bar by no more than their median over the window, which is
# itself at least the bar; or, in a window whose disks waited 0.5 ms or more for each I/O while the node
# wrote no more than 3,400 bytes for each command, an order median within its bar, the median hold of every
# sync and the generator's median lateness, or one whose node's own median stands within the bar and the
# hold. The run's log then replays to its roots. It fails if either measured leg
# breaks the bar, with a loaded runner's tolerance, also in the windows the storage does not excuse, or did
# not measure what it claims: a
# request refused, rejected or unanswered, a subscriber that took no frame, lost its connection or had not
# taken the leg's last commands, or no fill or stamped price. The 5 ms order-to-fill p50 bar is held on
# CI's Linux runners; on macOS each batch's sync is a full flush of about 3.5 ms, which puts a Mac's p50
# near the bar.
#
# Needs only Cargo: the venues and the screening source are loopback stand-ins, on free ports, with
# private temporary data. The screening source answers each call after a remote source's round trip,
# LOAD_SOURCE_DELAY_MS (200); the bar holds the market orders of traders that sent a screened request
# within the screening bound, whose decisions the node keeps fresh, and those of traders that wait for
# the source, or may, or that queue behind another trader's wait on their client's one connection,
# print apart. The environment sizes the run:
# LOAD_ACCOUNTS (100000), LOAD_TRADERS (2000),
# LOAD_SUBSCRIBERS (256), LOAD_LEG_SECS (120), LOAD_CRYPTO_RATE (every crypto market's price commands
# a second; by default each market's median second in `dev-venue-load.sh --soak`, whose busiest
# second, 116 for BTC-USD, a run at LOAD_CRYPTO_RATE=116 holds throughout) and LOAD_RWA_MOVES (each
# other market's mid moves a second on each of its connections, at most two on CME Group's). CI runs
# it at 10,000 accounts.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "${1:-}" == "--ramp" ]]; then
  export LOAD_RAMP=1
fi
test=load_scenario::dev_scenario_load
cargo_test=(cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib "$test" -- --ignored --exact)
# A renamed or moved test would otherwise pass by running nothing. The whole list is read before it is
# matched: `grep -q` closing the pipe at its first match fails the list's writer under pipefail.
listed="$(CARGO_INCREMENTAL=0 "${cargo_test[@]}" --list)"
grep -qx "$test: test" <<<"$listed" || {
  echo "the dev scenario test $test was not found" >&2
  exit 1
}
# The build leaves its output, some 460 MB on CI's runners, in the page cache, and the kernel writes it
# back once it is 30 seconds old (vm.dirty_expire_centisecs): on CI's book, inside the first leg, where
# that burst held the log's syncs, and every order waiting on one, for up to 250 ms. Writing it back
# first leaves the legs to the node's own writes.
sync
CARGO_INCREMENTAL=0 "${cargo_test[@]}" --nocapture

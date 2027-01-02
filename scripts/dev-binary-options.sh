#!/usr/bin/env bash
# Binary options, from protocol V107, on a dev node through the signed API, on deterministic time with isolated
# temporary state, BTC-USD's index at 100,000 on a Tuesday at 14:00 UTC: the dev genesis names binaries on
# BTC-USD and ETH-USD at the calibration study's values, and the engine lists a ladder when the operator sets a
# volatility level; nothing lists before one is set, and setting BTC-USD's lists a daily and a weekly ladder, each
# strike shown by GET /v1/binaries with its yes and no prices, its capacity and that it trades, and left out of
# /v1/markets; a signed market order buys yes in the strike nearest the index and opens no in the one above it, each
# fill's cash and the account read's holdings, balance and sell-back value as the engine books them; a sale that
# would turn yes into no and an order one contract past the capacity the read shows are each refused, and the
# capacity itself fills; a binary's order preview, quote ladder and position map each answer that it has none; a
# level eleven minutes old stops trading in every strike and the read says so, a new one restarts it, and forty
# minutes before the daily's expiry its strikes take no order; BTC-USD priced every second through the daily's 30
# minute settlement window, the tick at the expiry, and no price, settles the yes strike and the no one and pays each
# holder, the history listing each
# payout and the payouts read proving it against its strike's logged root, and the strikes leave the read; and the
# public log's replay and a restart report the same accounts and root, and `engine replay --micro-steps` runs every
# command again unit by unit, the settlement one holder a unit, to its events, digest and roots. The script also runs
# the test of the Warning alert `binary_vol_stale`. The alert pages once for each underlying of binary options that
# has no volatility level, or whose level is older than its staleness limit. The alert resolves once a level within
# that limit is set. It also resolves once neither the parameters nor a listed series refer to the underlying. Then
# the volatility worker
# (`engine admin sync-binary-vol --watch`) against a loopback stand-in for its source and a node: a level read and
# signed, a reading past the steps clamped to what a set may take, one that cannot be real never signed and paged, a
# failing source paged and resolved, and a restarted worker resuming from the node's level. Needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  api::access_tests::levels_scenario::binary_options::dev_scenario_binary_options_list_trade_refuse_and_settle_through_the_signed_api
  sequencer::metrics_tests::the_binary_vol_alert_pages_once_per_stale_underlying_and_resolves_when_a_level_prices
  api::benchmark_tests::binary_vol::dev_scenario_binary_vol_worker_keeps_the_level_inside_what_a_set_may_take_and_pages_when_it_cannot
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

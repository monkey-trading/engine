#!/usr/bin/env bash
# Runs the dev scenario for binary options, which exist in protocol version `V107` and later. The scenario runs on a dev
# node through the signed API, with deterministic time and isolated temporary state. BTC-USD's index is 100,000 on a
# Tuesday at 14:00 UTC. The script needs only Cargo, and it runs three engine-node tests.
#
# The dev genesis sets binary options on BTC-USD and ETH-USD at the values of the calibration study. The engine lists a
# ladder when the operator sets a volatility level. The first test checks these results in order:
#   1. Nothing is listed before a level is set. Setting BTC-USD's level lists a daily ladder and a weekly ladder.
#      `GET /v1/binaries` shows each strike with its yes and no prices, its capacity and whether it trades. Strikes do
#      not appear in `/v1/markets`.
#   2. A signed market order buys yes in the strike nearest the index. A signed market sell order opens no in the strike
#      above it. The
#      cash of each fill, and the holdings, balance and sell-back value in the account read, match the engine's books.
#   3. A sale that would turn yes into no is rejected. An order one contract past the capacity that the read shows is
#      rejected. An order for exactly the capacity fills.
#   4. A binary's order preview, quote ladder and position map each answer that the binary has none.
#   5. A level that is eleven minutes old stops trading in every strike, and the read says so. A new level restarts
#      trading. Forty minutes before the daily's expiry, its strikes take no order.
#   6. BTC-USD is priced every second through the daily's 30-minute settlement window. The tick at the expiry settles the
#      yes strike and the no strike, and a price never settles a strike. Each strike pays its holder. The history lists
#      each payout, and the payouts read proves it against the logged root of its strike. The strikes leave the read.
#   7. The replay of the public log and a restart report the same accounts and root. `engine replay --micro-steps` runs
#      every command again, one unit at a time, with the settlement paying one holder in each unit. It checks each
#      command against its events, its digest and the roots.
#
# The second test checks that the alert for a stale level pages once for each stale underlying, and resolves when a level
# prices. The third test runs the volatility worker,
# `engine admin sync-binary-vol --watch`, against a loopback stand-in for its source and against a node. It checks these
# results:
#   - The worker reads a level and signs it.
#   - A reading beyond the steps is clamped to what a set may take.
#   - A reading that cannot be real is never signed, and the worker pages.
#   - A failing source is paged and then resolved.
#   - A restarted worker resumes from the node's level.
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
  # Without this check, a renamed or moved test would pass by running no test.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

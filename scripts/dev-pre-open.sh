#!/usr/bin/env bash
# The pre-open window, from protocol V112, on a dev node through the signed order, cancel and levels routes and the
# market, account and notice reads, on deterministic time with isolated temporary state: WTI after the weekend and
# US500 after its daily break each enter a window five minutes before their open, in which a market order waits and
# nothing fills, and the open's first price reopens each at one price, filling the triggered stop loss first, then the
# resting limit, stop and waiting orders in order id order, then a close-out at the same price; then the node resumes
# from its log cut back to a checkpoint, as a takeover's start cuts it, through the rollback kept beside the log,
# serves the rollback with the notice, holds a resting order cancelled in the span rolled back on the book again, takes
# its cancel and a stop loss raised through the levels route in the 30-minute window while the market reads shut, and
# fills nothing before the reopening price, where the stop loss closes before a waiting buy; and the public log's
# replay and a restart reporting the same state. In the part with the rollback, the position, its stop loss, the resting
# limit and the waiting buy are all in BTC-USD.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::pre_open_scenario::dev_scenario_markets_reopen_through_their_pre_open_windows_at_one_price
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# Runs the pre-open window scenario on a dev node. This feature exists in protocol version `V112` and later.
#
# The scenario uses the signed order, cancel and levels routes and the market, account and notice endpoints. It runs on
# deterministic time with isolated temporary state. The scenario checks the following:
#
# 1. WTI after the weekend, and US500 after its daily break, each enter a window five minutes before their open. In the
#    window, a market order waits and nothing fills.
# 2. The first price of the open reopens each market at one price. It fills the triggered stop loss first. Then it fills
#    the resting limit, the stop and the waiting orders, in order id order. Then it runs a close-out at the same price.
# 3. The node resumes from its log, cut back to a checkpoint in the way that the start of a takeover cuts it. The resume
#    uses the rollback that is stored beside the log. The node serves the rollback with the notice.
# 4. A resting order that was cancelled in the span that was rolled back is on the book again.
# 5. In the 30-minute window, while the market reads shut, the node accepts that order's cancel and a stop loss that is
#    raised through the levels route. It fills nothing before the reopening price. At that price, the stop loss closes
#    before a waiting buy.
# 6. The replay of the public log, and a restart, report the same state.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::pre_open_scenario::dev_scenario_markets_reopen_through_their_pre_open_windows_at_one_price
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

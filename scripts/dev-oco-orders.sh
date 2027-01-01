#!/usr/bin/env bash
# Runs the one-cancels-other order scenario on a dev node. This feature exists in protocol version `V99` and later.
#
# The scenario uses the signed pair, order, cancel and session-key routes, the account endpoint, the history, the replay
# of the public log and a restart. It runs on deterministic time with isolated temporary state. BTC-USD's index starts at
# 100,000. The scenario checks the following:
#
# 1. A breakout pair rests linked on one nonce and one screening. It holds a buy stop at 101,000 and a sell stop at
#    99,000. The buy stop fills at 101,500, and the sell stop is cancelled with it.
# 2. A pair of reduce-only exits is linked. Cancelling its stop leg cancels both legs.
# 3. A second pair of reduce-only exits is linked. Its take profit fills the long, clamped to the position, and cancels
#    its stop loss.
# 4. A fresh wallet places twelve pairs, which take 24 of the 25 places that its tier allows. A thirteenth pair is
#    rejected, and the rejection names the tier. A single order then takes the last place.
# 5. A session key signs a pair on its own nonce sequence. A pair with a leg that is altered after signing is rejected.
# 6. The history names the reason for each cancel.
# 7. The replay of the public log, and a restarted node, report the same linked orders. One of them fills after the
#    restart and cancels the other.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  api::access_tests::levels_scenario::oco_scenario::dev_scenario_oco_orders_cancel_each_other_on_a_fill_or_a_cancel
  api::access_tests::levels_scenario::oco_scenario::a_pair_is_one_screened_log_entry_on_one_nonce_and_a_session_key_may_send_it
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run: $test" >&2; exit 1; }
done

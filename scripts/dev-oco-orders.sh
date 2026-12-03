#!/usr/bin/env bash
# One-cancels-other orders, from protocol V99, on a dev node through the signed pair, order, cancel and session-key
# routes, the account read, the history, the public log's replay and a restart, on deterministic time with isolated
# temporary state and BTC-USD's index starting at 100,000: a breakout pair, a buy stop at 101,000 and a sell stop at
# 99,000, resting linked on one nonce and one screening, the buy stop filling at 101,500 and the sell stop
# cancelled with it; a pair of reduce-only exits, whose stop leg's cancel cancels both, and a second pair whose
# take profit fills the long, clamped to it, and cancels its stop loss; a fresh wallet's twelve pairs taking 24 of
# its tier's 25 places, a thirteenth pair refused naming the tier and a single order taking the last place; a
# pair signed by a session key on its own nonce sequence, and one with a leg altered after signing refused; and
# the history naming each cancel's reason, the public log's replay and a restarted node reporting the same
# linked orders, one of which fills after the restart and cancels the other.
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

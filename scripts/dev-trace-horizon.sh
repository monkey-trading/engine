#!/usr/bin/env bash
# The dispute's horizon (protocol V120) on a node's sequencer built with `short-horizon`, whose horizon is 2^8
# micro-steps a command with 2^4 kept for its end, under config/dev.toml's genesis, on deterministic time with
# isolated temporary state:
#  1. twenty clients hold BTC-USD, and a quiet price there is counted and fits the horizon;
#  2. the node stops for 400 days; a price stamped at the end waits while the sequencer sequences ticks, each
#     deferred where its count reaches the horizon less its reserve or where the 366 boundaries a command catches
#     up on run out, and the price then applies undeferred;
#  3. replayed, every tick the horizon deferred counted exactly the horizon less its reserve, and every other
#     counted command less;
#  4. the log replays, and a restart recovers it, to the same state root;
#  5. ninety clients hold BTC-USD at ten times their cash, and a crash whose close-outs pass the horizon is undone and
#     refused under Critical `trace_horizon_refused`, while the next price applies, and every unit of the log runs
#     again from its witness as `engine replay --micro-steps --witness` runs it, the refusal's return included;
#  6. so many clients hold BTC-USD that a day's rollover alone passes the horizon: the catch-up's tick is refused
#     naming it, sequencing halts under Critical `trace_horizon_stalled`, the price that waited is answered with
#     nothing, and a restart halts again;
#  7. the engine's own horizon unit tests run on the build, its constants among them.
# Needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  sequencer::tests::trace_horizon::dev_scenario_a_catch_up_defers_where_its_count_reaches_the_horizon_and_a_quiet_price_fits
  sequencer::tests::trace_horizon::dev_scenario_a_crash_past_the_horizon_is_refused_under_the_alert_and_the_next_price_applies
  sequencer::tests::trace_horizon::dev_scenario_a_rollover_that_alone_passes_the_horizon_halts_sequencing
)
# The engine's horizon unit tests under the same build, its constants among them.
output=$(cargo test -p engine-core --features short-horizon --locked --lib machine::horizon 2>&1) || { echo "$output"; exit 1; }
echo "$output"
grep -q '^test result: ok. [1-9]' <<<"$output" || { echo "the engine's horizon unit tests did not run" >&2; exit 1; }
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --features short-horizon --lib --locked "$test" -- --exact 2>&1) || {
    echo "$output"
    exit 1
  }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

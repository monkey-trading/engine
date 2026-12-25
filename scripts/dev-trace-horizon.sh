#!/usr/bin/env bash
# The dispute's horizon (protocol V115) on a node's sequencer built with `short-horizon`, whose horizon is 2^8
# micro-steps a command with 2^4 kept for its end, under config/dev.toml's genesis, on deterministic time with
# isolated temporary state:
#  1. twenty clients hold BTC-USD, and a quiet price there is counted and fits the horizon;
#  2. the node stops for 400 days; a price stamped at the end waits while the sequencer sequences ticks, each
#     deferred where its count reaches the horizon less its reserve or where the 366 boundaries a command catches
#     up on run out, and the price then applies undeferred;
#  3. replayed, every tick the horizon deferred counted exactly the horizon less its reserve, and every other
#     counted command less;
#  4. the log replays, and a restart recovers it, to the same state root.
# Needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  sequencer::tests::trace_horizon::dev_scenario_a_catch_up_defers_where_its_count_reaches_the_horizon_and_a_quiet_price_fits
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --features short-horizon --lib --locked "$test" -- --exact 2>&1) || {
    echo "$output"
    exit 1
  }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

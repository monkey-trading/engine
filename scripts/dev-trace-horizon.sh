#!/usr/bin/env bash
# This script is the dev scenario of the dispute's horizon, which applies in protocol version `V120` and later. The
# horizon limits the number of micro-steps that one command may take. The script runs three `engine-node` library
# tests on a node's sequencer, and then the engine's own horizon unit tests.
#
# The node is built with the `short-horizon` feature, which sets the horizon to 2^8 micro-steps for each command and
# keeps 2^4 of them for the end of the command. The tests use the genesis of `config/dev.toml`, deterministic time and
# isolated temporary state. They check these results:
#  1. Twenty clients hold BTC-USD. A quiet price there is counted and fits the horizon.
#  2. The node stops for 400 days. A price timestamped at the end then waits while the sequencer sequences ticks. A
#     tick is deferred where its count reaches the horizon less its reserve. A tick is also deferred where the 366
#     boundaries that one command catches up on run out. The price then applies without being deferred.
#  3. On replay, every tick that the horizon deferred counted exactly the horizon less its reserve. Every other
#     command counted fewer units.
#  4. The log replays to the same state root, and a restart recovers the same root.
#  5. Ninety clients hold BTC-USD at ten times their cash. A crash whose close-outs pass the horizon is undone and
#     rejected under the Critical alert `trace_horizon_refused`, and the next price applies. Every unit of the log
#     then runs again from its witness, in the way that `engine replay --micro-steps --witness` runs it. This
#     includes the unit that returns to the state before the rejected command.
#  6. So many clients hold BTC-USD that the rollover of one day alone passes the horizon. The tick that catches up is
#     rejected with a message that names the rollover. Sequencing halts under the Critical alert
#     `trace_horizon_stalled`, and the price that waited is answered with nothing. A restart halts again.
#  7. The horizon unit tests of the engine run on the same build. They include the tests of its constants.
#
# The script needs only Cargo, and it is for development builds only.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  sequencer::tests::trace_horizon::dev_scenario_a_catch_up_defers_where_its_count_reaches_the_horizon_and_a_quiet_price_fits
  sequencer::tests::trace_horizon::dev_scenario_a_crash_past_the_horizon_is_refused_under_the_alert_and_the_next_price_applies
  sequencer::tests::trace_horizon::dev_scenario_a_rollover_that_alone_passes_the_horizon_halts_sequencing
)
# This runs the engine's horizon unit tests on the same build. They include the tests of its constants.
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

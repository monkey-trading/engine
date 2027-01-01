#!/usr/bin/env bash
# Runs the option series scenario on a node's sequencer. This feature exists in protocol version `V104` and later.
#
# The scenario uses the genesis of `config/dev.toml`, which sets the option limits. It runs on deterministic time with
# isolated temporary state, and needs only Cargo. The scenario checks the following:
#
# 1. The operator lists a BTC-USD call through a signed admin command. The call is struck at the money and expires in 30
#    days. It has no mark yet, and it is never open.
# 2. A surface outside the limits is rejected. A surface inside the limits prices the call at BTC-USD's index.
# 3. BTC-USD rises by 3%, and the call's mark follows the index. A day later, at the same index, a new price leaves the
#    call worth less, because its time value falls.
# 4. Every mark equals the option price that follows from the index, the surface and the sequencer's timestamp. A restart
#    replays the log to the same marks, surface and state root.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  sequencer::tests::options::dev_scenario_an_option_series_is_marked_from_the_index_the_surface_and_time_and_recovers
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

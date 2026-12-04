#!/usr/bin/env bash
# Option series (protocol V104) on a node's sequencer under config/dev.toml's genesis, which names the option
# bounds, on deterministic time with isolated temporary state:
#  1. the operator lists a BTC-USD call struck at the money, expiring in 30 days, through a signed admin
#     command: it has no mark yet and is never open;
#  2. a surface outside the bounds is refused; one inside prices the call at BTC-USD's index;
#  3. BTC-USD rises 3%: the call's mark follows the index; a day on, at the same index, a new price leaves
#     the call worth less, as its time value falls;
#  4. every mark equals the option price from the index, the surface and the sequenced time, and a restart
#     replays the log to the same marks, surface and state root.
# Needs only Cargo.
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

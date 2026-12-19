#!/usr/bin/env bash
# The micro-steps dev scenario, on a dev node on deterministic time with isolated temporary state:
#   1. 2,000 accounts are funded, MONKEY emissions start, and each loses on a BTC round trip;
#   2. the period closes at its end, allocating its budget to each account;
#   3. a multi-order whose ETH-USD leg slips is refused, and a quote naming a 200 KiB source is refused at its cap;
#   4. `engine replay --micro-steps` runs every command of the log again unit by unit, as a replay dispute dissects
#      it, to the events the log holds and the entry's digest in the command prefix, and the state at each
#      checkpoint to its root, printing each case's units and largest read;
#   5. claims inside the period close and the multi-order agree when computed twice.
# Passes with `PASS: every command replays unit by unit to its events, digest and roots, and claims agree`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::micro_steps::dev_scenario_micro_steps_replay_every_command_unit_by_unit
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

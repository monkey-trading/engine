#!/usr/bin/env bash
# The micro-steps dev scenario, on a dev node on deterministic time with isolated temporary state:
#   1. 2,000 accounts are funded, MONKEY emissions start, and each loses on a BTC round trip;
#   2. the period closes at its end, allocating its budget to each account;
#   3. a multi-order whose ETH-USD leg slips is refused, and a quote naming a 200 KiB source is refused at its cap;
#   4. `engine replay --micro-steps` runs every command of the log again unit by unit, as a replay dispute dissects
#      it, to the events the log holds and the entry's digest in the command prefix, and the state at each
#      checkpoint to its root, printing each case's units and largest read;
#   5. claims inside the period close and the multi-order agree when computed twice;
#   6. on the launch book of 3,000 accounts, a fifth of BTC-USD's holders below their close-out level, one price a
#      tenth down replays whole and unit by unit, each unit from its continuation's encoding, to the same events,
#      root and entry digest, its close-outs one position a unit, printing its units and largest read.
# The levels, trailing-stop, guaranteed-stop, portfolio-margin, multi-leg, toxicity, corporate-action, weekend
# margin and volume benefits scenarios (`scripts/dev-position-levels.sh` and the others) each replay their node's log
# unit by unit too.
# Passes with `PASS: every command replays unit by unit to its events, digest and roots, and claims agree`, then
# `CRASH accounts=3000 ...`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::micro_steps::dev_scenario_micro_steps_replay_every_command_unit_by_unit
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
crash=a_3000_account_crash_replays_both_ways
output=$(cargo test -p engine-core --test micro_steps --locked "mass::$crash" -- --exact --ignored --nocapture 2>&1) ||
  { echo "$output"; exit 1; }
echo "$output"
grep -q '^CRASH accounts=3000 ' <<<"$output" || { echo "the crash case did not run" >&2; exit 1; }

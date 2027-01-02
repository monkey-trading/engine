#!/usr/bin/env bash
# This script runs the micro-steps dev scenario. The scenario runs on a dev node with deterministic time and
# isolated temporary state. It runs these steps, and checks their results:
#   1. 2,000 accounts are funded, MONKEY emissions start, and each account loses on a BTC round trip.
#   2. The period closes at its end, and allocates its budget to each account.
#   3. A multi-order whose ETH-USD leg slips is rejected. A quote that names a 200 KiB source is rejected at its cap.
#   4. `engine replay --micro-steps` runs every command of the log again, unit by unit, as a replay dispute
#      dissects it. Each command reaches the events that the log holds and the entry's digest in the command prefix.
#      The state at each checkpoint reaches the checkpoint's root. The replay prints each case's units and largest
#      read.
#   5. Claims inside the period close and the multi-order agree when they are computed twice.
#   6. On the launch book of 3,000 accounts, a fifth of BTC-USD's holders are below their close-out level. One price
#      a tenth down replays whole and unit by unit, each unit from its continuation's encoding. Both replays reach
#      the same events, root and entry digest. The close-outs run one position a unit. The replay prints its units
#      and largest read.
#
# The levels, trailing-stop, guaranteed-stop, portfolio-margin, multi-leg, toxicity, corporate-action, weekend margin
# and volume benefits scenarios also replay their node's log unit by unit. Their scripts are
# `scripts/dev-position-levels.sh` and the scripts beside it.
#
# The scenario passes when it prints `PASS: every command replays unit by unit to its events, digest and roots, and
# claims agree`, and then prints `CRASH accounts=3000 ...`.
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

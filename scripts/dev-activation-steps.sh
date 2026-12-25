#!/usr/bin/env bash
# The activation steps dev scenario, on a dev node on deterministic time with isolated temporary state:
#   1. under V97, 400 traders hold BTC, and 8 owners open 16 sub-accounts, each losing on a BTC round trip and taking
#      a toxicity score;
#   2. the node activates the latest version over the book;
#   3. `engine replay --micro-steps` runs every command of the log again unit by unit, as a replay dispute dissects
#      it, to the events the log holds, the entry's digest in the command prefix and the state at each checkpoint to
#      its root, printing the activation's units and largest read;
#   4. the activation's migration joins each sub-account's standing to its owner's one sub-account a unit and walks
#      the markets one a unit.
# Passes with `PASS: the activation from V97 to the latest replays unit by unit, one sub-account and market a unit`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::micro_steps::activation_steps::dev_scenario_activation_steps_replay_unit_by_unit
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

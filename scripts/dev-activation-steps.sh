#!/usr/bin/env bash
# Runs the activation steps dev scenario. It runs on a dev node with deterministic time and isolated temporary state.
# The scenario checks that a protocol activation over a book of accounts replays unit by unit. The script runs one
# engine-node test and checks that the test ran.
#
# The scenario does these steps in order:
#   1. In protocol version `V97`, 400 traders hold BTC. Eight owners open 16 sub-accounts. Each sub-account loses on a
#      BTC round trip and receives a toxicity score.
#   2. The node activates the latest protocol version over the book.
#   3. `engine replay --micro-steps` runs every command of the log again, one unit at a time, in the way that a replay
#      dispute dissects a command. It checks each command against the events that the log holds and against the entry's
#      digest in the command prefix. It checks the state at each checkpoint against the checkpoint's root. It prints
#      the activation's units and its largest read.
#   4. The migration of the activation joins the standing of each sub-account to its owner's standing, one
#      sub-account in each unit. It also processes the markets, one market in each unit.
#
# The script passes with `PASS: the activation from V97 to the latest replays unit by unit, one sub-account and market a unit`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::micro_steps::activation_steps::dev_scenario_activation_steps_replay_unit_by_unit
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Without this check, a renamed or moved test would pass by running no test.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# Signed localhost TLS/API scenario with deterministic venue time and isolated temporary state, whose log replays
# unit by unit, as a replay dispute dissects each command, to its events, digests and roots, then the corporate
# snapshots per holder on 2,000 holders, with the activation between a capture and its open replayed unit by unit.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
for test in \
  api::admin_tests::corporate::corporate_actions_dev_scenario_signed_dividend_split_restart_and_replay \
  api::access_tests::micro_steps::corporate_snapshots::dev_scenario_corporate_snapshots_per_holder_and_the_activation_between_a_capture_and_its_open
do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

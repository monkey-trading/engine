#!/usr/bin/env bash
# Runs the corporate-action dev scenarios of the node.
#
# The first test is a signed scenario over localhost TLS and the API, with deterministic venue time and isolated
# temporary state. It replays its log unit by unit, in the way that a replay dispute dissects each command, and checks
# each command's events, digest and checkpoint roots. The second test takes corporate snapshots for 2,000 holders. Its
# unit-by-unit replay includes the activation between a capture and its open.
#
# The script fails when a test does not run, because a renamed or moved test would otherwise pass by running nothing.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
for test in \
  api::admin_tests::corporate::corporate_actions_dev_scenario_signed_dividend_split_restart_and_replay \
  api::access_tests::micro_steps::corporate_snapshots::dev_scenario_corporate_snapshots_per_holder_and_the_activation_between_a_capture_and_its_open
do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

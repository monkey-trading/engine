#!/usr/bin/env bash
# Runs the operator limits scenario on a dev node.
#
# The scenario uses the real publisher worker, the signed admin API and TLS. It runs on deterministic time with isolated
# temporary state. The scenario checks the following:
#
# - A benchmark rate inside the cap applies, and a rate outside the cap is rejected.
# - The worker leaves a rejected rate out and signs the rest.
# - A stress floor at level 2 is rejected, and a stress floor at level 1 lapses after 72 hours.
# - A restart and a replay of the public log reach the same state.
# - The worker and the operator sign with both halves of the dev operator's hybrid key. A command with the ECDSA half
#   alone, or with the signature of another ML-DSA-65 key, is rejected as an invalid signature.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::benchmark_tests::operator_bounds::dev_scenario_the_operator_is_bounded_on_benchmark_rates_and_the_stress_floor
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

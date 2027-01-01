#!/usr/bin/env bash
# Runs the seven-day notice scenario on a dev node. This feature exists in protocol version `V49` and later.
#
# The notice applies to the stress parameters and to the markup of a listed market. The scenario uses `engine admin`, the
# signed admin route and TLS. It runs on deterministic time with isolated temporary state. Each change is rejected when
# it has no notice, and is rejected before the time of its notice. It applies at that time. The public log replays to
# the same state.
#
# In protocol version `V108` and later, `engine admin` signs with both halves of the dev operator's hybrid key. A command
# with the ECDSA half alone, or with the signature of another ML-DSA-65 key, is rejected as an invalid signature.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::admin_tests::notice::dev_scenario_stress_parameters_and_a_markup_move_only_after_a_seven_day_notice
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

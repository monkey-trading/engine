#!/usr/bin/env bash
# Runs the flow report's dev scenario, on a dev node on deterministic time with isolated temporary state.
#
# The node writes BTC and ETH fills before and after a research piece's publication, with the index set at each
# horizon. The scenario runs `engine flow-report` over the node's log directory and over its archive's URL, and checks
# these outcomes:
#   1. The report's fills and baseline are the fills before and after the publication, for each market and side.
#   2. Each fill's markouts at 5 s, 1 h and 1 d equal the markouts worked out by hand from the fill's index and side.
#   3. The report reads the log from the node's URL in the same way as from its directory.
#   4. The report names no account, and a second run rejects overwriting the report.
#
# The script prints `PASS: the report holds the hand-worked markouts and no account`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::flow_report::dev_scenario_flow_report_marks_a_pieces_fills_against_a_baseline
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# The test must report that it ran, because a renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

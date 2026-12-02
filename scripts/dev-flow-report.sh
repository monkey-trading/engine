#!/usr/bin/env bash
# The flow report's dev scenario, on a dev node on deterministic time with isolated temporary state: BTC and ETH
# fills before and after a research piece's publication, with the index set at each horizon, and `engine
# flow-report` over the node's log directory and over its archive's URL:
#   1. the report's fills and baseline are the ones before and after the publication, per market and side;
#   2. each fill's markouts at 5 s, 1 h and 1 d are the ones worked out by hand from the fill's index and side;
#   3. the log reads from the node's URL as from its directory;
#   4. the report names no account, and a second run refuses to overwrite it.
# Passes with `PASS: the report holds the hand-worked markouts and no account`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::flow_report::dev_scenario_flow_report_marks_a_pieces_fills_against_a_baseline
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

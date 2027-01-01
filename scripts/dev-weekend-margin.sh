#!/usr/bin/env bash
# This script runs the weekend margin's dev scenario. The weekend margin applies in protocol version `V60` and later.
#
# The scenario runs a dev node on deterministic time, with isolated temporary state. It sends signed orders and
# withdrawals, reads the market and account endpoints, and calls the admin route over TLS. It checks these cases:
#   1. A 100x WTI long that is opened mid-week cannot add to its position from two hours before Friday's close.
#   2. When the weekend gap starts, the node closes out that long at the last price before the gap.
#   3. A long that holds the 7.5% weekend margin stays open. It may withdraw only an amount that leaves it that
#      margin over the gap.
#   4. At Sunday's open, the normal margin applies again.
#   5. The node rejects a calendar change that would narrow the gap. It also rejects a relisting that changes the
#      weekend margin without notice.
#   6. The public log replays to the same state, both whole and unit by unit. The unit-by-unit replay runs each
#      command in the way that a replay dispute runs it. It checks the logged events, each entry's digest and each
#      checkpoint's root. A restart recovers the same state root.
#
# The script runs one `engine-node` library test, and it fails if that test does not run. It does not run any other
# test.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::weekend_margin::dev_scenario_wti_meets_its_weekend_margin_from_two_hours_before_the_close
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Cargo reports success when a test filter matches no test, so a renamed or moved test would pass without running.
# The check below fails in that case.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

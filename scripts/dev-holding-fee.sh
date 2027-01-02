#!/usr/bin/env bash
# This script runs the dev scenario for the holding-time profit fee, which applies in protocol version `V55` and
# later.
#
# The scenario runs on a dev node with deterministic time and isolated temporary state. It uses the signed order and
# admin routes, the admin route over TLS, and the account and house reads. It checks that:
#   1. Closing a BTC long pays the curve's fee for the hold that the clock gives. The fee is charged on the realised
#      profit after the spread.
#   2. Adding to a position moves its open time to the size-weighted average.
#   3. Reversing a position restarts its open time.
#   4. A close-out of a winning position pays the fee at that position's hold.
#   5. A cut of the profit fee below its launch value is rejected, and a raise after a notice applies from the
#      notice's time.
#   6. A notice extends the curve to 30 minutes. A position is then held for a day and added to. In protocol version
#      `V57` and later, the add counts the position's age as at most 15 minutes, which is the launch curve's last
#      hold. The position therefore closes at the launch curve's 15-minute clamp.
#   7. The public log replays to the same state, and a restart recovers that state.
#
# The script runs one Rust test and fails when that test does not run.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::holding_fee::dev_scenario_a_gain_pays_the_fee_its_hold_gives_and_the_fee_moves_only_up
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# This script is the dev scenario of the benefits of volume tiers, which apply in protocol version `V68` and later. It
# runs one `engine-node` library test on a dev node, through the signed order and admin routes and the account read.
# The test runs on deterministic time with isolated temporary state. The node's tier table is the dev table with the
# benefits that the activation sets. Its thresholds are low enough that a few fills reach them.
#
# The test compares a wallet at tier 2 with a wallet at tier 0. It checks these results:
#   1. Each wallet holds a winning BTC-USD position for 45 minutes. The tier 2 wallet pays 9% of the profit, and the
#      tier 0 wallet pays 10%.
#   2. Each wallet holds a position over a rollover. The markup of the tier 2 wallet is a tenth lower.
#   3. Each wallet closes a position after 2 minutes, and both pay the rate of the hold curve.
#   4. Each wallet makes the same loss in one MONKEY period. The weight of the tier 2 wallet is 1.25 times its loss.
#   5. The public log replays unit by unit, in the way that a replay dispute dissects each command, to its events,
#      digests and roots. It also replays as a whole to the same state, and a restart recovers that state.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::volume_benefits::dev_scenario_a_higher_tier_pays_less_fee_and_financing_and_earns_more_emissions
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

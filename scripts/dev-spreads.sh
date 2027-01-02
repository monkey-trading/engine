#!/usr/bin/env bash
# Runs the dev scenario of the spreads of protocol version `V52` on a dev node.
#
# The scenario uses the signed order and admin routes, the admin route over TLS, and the signed quote stream.
# It runs on deterministic time with isolated temporary state. It checks the following:
#   - Two accounts open and close opposite BTC positions of $1m, $5m and $12m, in legs through every band. One
#     account trades EUR-USD at its 0.4 bp first band. Each fill pays its band's charge on the open and on
#     the close.
#   - The quote stream steps through the bands that a close crosses, and it covers every smaller order.
#   - Listings below a floor, a band change without a notice, and a stress level's size spread multiplier of
#     0x are rejected.
#   - A band and margin change that was announced with notice applies at its time.
#   - A close-spread ceiling below the launch close charge is rejected.
#   - A ceiling adoption for a market that is not yet listed binds that market's proposed listing. Any other
#     listing of the market is rejected. The proposed listing is rejected while its close charge exceeds its
#     ceiling, and it lists once the charge does not.
#   - The public log replays to the same state, and a restart recovers it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::spreads::dev_scenario_every_fill_pays_its_spread_and_curves_move_only_after_notice
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Fails the script when the test was renamed or moved. A filter that matches no test
# would otherwise run nothing and pass.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

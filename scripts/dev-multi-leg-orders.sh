#!/usr/bin/env bash
# Runs the multi-leg order scenario on a dev node. This feature exists in protocol version `V101` and later.
#
# The scenario uses the signed order route, the preview route and the public log. It runs on deterministic time with
# isolated temporary state. One test runs. It uses the genesis of `config/dev.toml` with a BTC-USD/ETH-USD group and
# 2.5% bands. The test also sets the tier floors of the earned leverage scenario. The test checks the following:
#
# 1. Account A holds about $20,000. A lone $450k BTC-USD long is rejected for margin. A pair of a BTC-USD leg and an
#    ETH-USD leg, each $450k, fills as one order, on one nonce and one screening, in one group. The `group` field of
#    `multi_order_accepted` is the sequence number of the command.
# 2. An order whose ETH-USD leg slips is rejected at that leg. So is an order whose ETH-USD leg is past the house's
#    capacity. Each rejection names the leg's index and reason, and leaves A's account and the house unchanged. Each of
#    these orders uses its one nonce. An order over A's combined margin is rejected as a whole, and names no leg.
# 3. The preview route reads the fills of the pair, and the rejection of the order over the margin, as the order gives
#    them.
# 4. After the exchange closes, an order that adds an AAPL leg is rejected at that leg's index, and leaves A unchanged.
# 5. A closes the pair in one reduce-only order that is larger than both positions, and then holds nothing.
# 6. The public log replays to the same state, and a restart recovers the root that the replay reaches.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  api::access_tests::batch::multi::scenario::dev_scenario_a_multi_leg_order_fills_every_leg_or_none
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done

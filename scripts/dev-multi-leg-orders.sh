#!/usr/bin/env bash
# Multi-leg orders (V101) on a dev node through the signed order route, the preview route and the public log, on
# deterministic time with isolated temporary state. One test runs, on config/dev.toml's genesis with a BTC-USD/ETH-USD group,
# 2.5% bands and the earned leverage scenario's tier floors set by the test:
#  1. A, on about $20,000, is refused a lone $450k BTC-USD long for margin, and a BTC-USD/ETH-USD pair of $450k
#     each fills as one order, on one nonce and one screening, in one group (`multi_order_accepted`'s `group`
#     is the command's seq).
#  2. An order whose ETH-USD leg slips, and one whose ETH-USD leg is past the house's capacity, are refused at
#     that leg, naming its index and reason, and leave A's account and the house as they were, each having used
#     its one nonce; an order over A's combined margin is refused as a whole, naming no leg.
#  3. The preview route reads the pair's fills and the over-margin order's refusal as the order gives them.
#  4. After the exchange closes, an order that adds an AAPL leg is refused at its index, leaving A as it was.
#  5. A closes the pair in one reduce-only order sized past both positions, and holds nothing.
#  6. The public log replays to the same state, and a restart recovers the root it replays to.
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

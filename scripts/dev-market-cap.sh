#!/usr/bin/env bash
# This script runs the dev scenario for the market cap, which applies in protocol version `V113` and later. The
# scenario runs on a node's sequencer under the genesis of `config/dev.toml`, plus a labelled fixture of copies of
# BTC-USD. It uses deterministic time and isolated temporary state.
#
# A log lists at most 256 markets that are not binary strikes. The fixture leaves six of those places free. The
# scenario checks that:
#   1. BTC-USD's volatility level makes the engine list its binary ladders. The ladders take no places.
#   2. The operator's six option series take the six places, through signed admin commands.
#   3. A seventh series, a further market and a knock-out pair are each rejected with a reason that names the cap.
#   4. A relisting adds no market.
#   5. ETH-USD's volatility level makes the engine list its ladders at the cap.
#   6. A restart replays the log to the same markets and the same state root.
#
# The script needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=sequencer::tests::market_cap::dev_scenario_listings_stop_at_256_markets_that_are_not_binary_strikes_and_recover
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

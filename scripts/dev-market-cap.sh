#!/usr/bin/env bash
# The market cap, from protocol V113, on a node's sequencer under config/dev.toml's genesis plus a labelled fixture of
# copies of BTC-USD that leaves six places of the 256 a log lists for markets that are not binary strikes, on
# deterministic time with isolated temporary state: BTC-USD's volatility level has the engine list its binary ladders,
# which take no place, the operator's six option series take the places through signed admin commands, a seventh
# series, a further market and a knock-out pair are each refused naming the cap, a relisting adds no market, ETH-USD's
# volatility level has the engine list its ladders at the cap, and a restart replays the log to the same markets and
# state root.
# Needs only Cargo.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=sequencer::tests::market_cap::dev_scenario_listings_stop_at_256_markets_that_are_not_binary_strikes_and_recover
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

#!/usr/bin/env bash
# This script runs the witness dev scenario. The witness rules that it tests apply in protocol version `V116` and later.
#
# The scenario runs a dev node on deterministic time, with isolated temporary state. The node's log starts under `V115`,
# so the node activates `V116` on a populated book. The scenario has these stages:
#   1. An owner opens two sub-accounts and funds one. The family and a second wallet trade BTC. The owner rests an ETH
#      limit order, and the second wallet bets on a BTC daily strike.
#   2. `V116` activates. The activation writes the count leaf of each account that has orders, markouts or bets, one
#      account in each unit.
#   3. The book trades on. BTC is priced each second, and an account adds to its position. The markouts fall due, and
#      the limit order fills. The second wallet places a second bet, and an account withdraws.
#   4. `engine replay --micro-steps --witness` runs every unit from `V116` on again. Each unit runs from a pruned
#      witness of the list that an honest side posts, padded with a genuine account and with an address that
#      holds no account. The replay must reach the claim that the whole replay reaches.
#   5. A witness that omits one of the following is either rejected or reaches the same claim. The items are an owner,
#      an order, a position, a request nonce, a markout, a markout spread, a bet holding and a queued withdrawal. The
#      activation's count walk is outside this check, because a step rejects its units.
#   6. The public log replays, and a restart recovers its root.
#
# The test prints `PASS: every unit after V116's activation walk runs from its witness, and witnesses missing a member
# are refused` when it passes.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::witness::dev_scenario_every_unit_runs_from_a_pruned_padded_witness
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Cargo reports success when a test filter matches no test, so a renamed or moved test would pass without running.
# The check below fails in that case.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

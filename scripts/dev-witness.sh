#!/usr/bin/env bash
# The witness dev scenario, on a dev node on deterministic time with isolated temporary state, its log starting under
# V115 so that it activates V116 on a populated book:
#   1. an owner opens two sub-accounts and funds one, the family and a second wallet trade BTC, the owner rests an ETH
#      limit, and the second wallet bets on a BTC daily strike;
#   2. V116 activates and writes each account's count leaf, one account a unit;
#   3. the book trades on: BTC priced each second, an add, the markouts falling due, the limit filling, a second bet
#      and a withdrawal;
#   4. `engine replay --micro-steps --witness` runs every unit from V116 on again from a pruned witness of the list an
#      honest side posts, padded with a genuine account and an address that holds none, to the whole replay's claim;
#   5. witnesses missing an owner, an order, a position, a request nonce, a markout, a markout spread, a bet holding
#      and a queued withdrawal are refused or reach the same claim, outside the activation's count walk, whose units a
#      step refuses;
#   6. the public log replays, and a restart recovers its root.
# Passes with `PASS: every unit after V116's activation walk runs from its witness, and witnesses missing a member are
# refused`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::levels_scenario::witness::dev_scenario_every_unit_runs_from_a_pruned_padded_witness
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

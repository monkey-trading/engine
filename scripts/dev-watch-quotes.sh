#!/usr/bin/env bash
# Runs the watcher's quote check dev scenario on an isolated Anvil chain, on the price vote scenario's stage.
#
# On that stage, the vault names a PriceVote over a bond escrow, three stakers run the voter that `engine vote` runs,
# and a dev node posts its checkpoints. The node prices BTC-USD and ETH-USD through its real venue feed, from a
# loopback stand-in for Kraken's book stream. A watcher over the node's log opens a connection to a second stand-in of
# its own, and reads Kraken's published trades from a third. The scenario checks these steps:
#   1. The quotes that the node logs are checked, and found inside the tolerance.
#   2. The engine rejects a Prices command that names a source the listing does not name. The watcher reports the
#      quote as unchecked.
#   3. For WATCH_HONEST_MINUTES minutes, 60 by default, honest books raise no false quote and no challenge.
#   4. The node's stand-in alone sends BTC-USD books 40 bps above the true price for a moment. The watcher finds the
#      logged quote outside its record. The node then stops, and the watcher restarts over a copy of the node's log, so
#      its own check agrees the checkpoint that holds the quote. The watcher finds the quote outside the published
#      trades too. It pages the quote as false, and challenges it in that checkpoint.
#   5. The three stakers find the quote outside, and the vote upholds the challenge. That strikes the checkpoint's
#      epoch and returns the watcher's bond.
#
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::price_vote::watched::dev_scenario_a_watcher_challenges_a_false_quote_and_stakers_uphold_it 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

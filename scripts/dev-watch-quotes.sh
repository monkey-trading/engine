#!/usr/bin/env bash
# Runs the watcher's quote check dev scenario on an isolated Anvil chain, on the price vote scenario's stage: the vault
# names a PriceVote over a bond escrow, three stakers run the voter `engine vote` runs, and a dev node posts its
# checkpoints. The node prices BTC-USD and ETH-USD through its real venue feed from a loopback stand-in for Kraken's
# book stream, and a watcher over its log opens a connection to a second stand-in of its own and reads Kraken's
# published trades from a third. It checks: the quotes the node logs are checked and found inside the tolerance; a
# Prices command naming a source the listing does not name is refused by the engine and reported unchecked by the
# watcher; for WATCH_HONEST_MINUTES minutes (60 by default) honest books raise no false quote and no challenge; and the
# node's stand-in alone sends BTC-USD books 40 bps above the truth for a moment, which the watcher finds outside its
# record; the node then stops and the watcher restarts over a copy of its log, so its own check agrees the checkpoint
# that holds the quote; the watcher finds the quote outside the published trades too, pages it as false and challenges
# it in that checkpoint, the three stakers find outside, and the vote upholds, striking the checkpoint's epoch and
# returning the watcher's bond.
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

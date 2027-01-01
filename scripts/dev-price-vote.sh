#!/usr/bin/env bash
# Runs the price vote scenario on an isolated Anvil chain.
#
# The vault has its holds contract and a `PriceVote` contract over a bond escrow, at the interim bonds. The commit
# and reveal periods are one minute each, which is the least that the contract accepts, and the scenario warps past
# them. The scenario also uses the deployment's quorum, slash and first rule set. The registry follows the vault, and
# the vault points to the registry, whose staking contract weighs the votes.
#
# Three stakers stake MONKEY 50:30:20. Each runs the voter that `engine vote` runs. Each voter uses the custody quorum,
# its own key, the dev node's log as its copy, and its own loopback stand-in for the published trades of Coinbase. The
# node posts its checkpoints to the vault, and its price vote watch reads the vote. The scenario checks the following:
#
# 1. A challenge of an honest quote holds its checkpoint. The voter decodes the challenge as opened, and the node raises
#    `price_challenged`. Every voter answers inside, and a voter resolves the challenge as rejected. The hold ends. The
#    voters claim the forfeited bond pro rata, and pay their USDC out of the escrow to their accounts. The alert
#    resolves.
# 2. A challenge that no voter answers resolves as inconclusive, without a quorum. The doubled bond comes back, less the
#    inconclusive forfeit, which the vault books as house capital. No voter is paid.
# 3. A challenge of a quote that the stand-ins of two stakers contradict is upheld by their 80%. It strikes the epoch of
#    the checkpoint and retires the signer. The bond is returned. The inside voter is slashed 10% of its stake, which the
#    node mirrors, and that amount is paid to the two outside voters pro rata.
# 4. The node's log replays to its roots.
#
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::price_vote::dev_scenario_stakers_reject_an_honest_quote_and_uphold_a_false_one

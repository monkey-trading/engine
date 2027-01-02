#!/usr/bin/env bash
# Runs the price vote scenario on an isolated Anvil chain. The vault names its holds and a PriceVote over a bond escrow
# at the interim bonds, with commit and reveal periods of a minute each, the least the contract takes, which the scenario
# warps past, and the deployment's quorum, slash and first rule set; the registry follows the vault and the vault names
# the registry, whose staking contract weighs the votes. Three stakers stake MONKEY 50:30:20 and each runs the voter
# `engine vote` runs, through the custody quorum, with its own key, the dev node's log as its copy and its own loopback
# stand-in for Coinbase's published trades; the node posts its checkpoints there and its price vote watch reads the vote.
# It checks: a challenge of an honest quote holds its checkpoint, the voter decodes it as opened and the node raises
# price_challenged; every voter answers inside, a voter resolves it rejected, the hold ends and the voters claim the
# forfeited bond pro rata and pay their USDC out of the escrow to their accounts, and the alert resolves; a challenge no
# voter answers resolves inconclusive without a quorum, the doubled bond comes back less the inconclusive forfeit, which
# the vault books as house capital, and no voter is paid; a challenge of a quote two stakers' stand-ins contradict is
# upheld by their 80%, striking the checkpoint's epoch and retiring the signer, returning the bond, slashing the inside
# voter 10% of its stake, which the node mirrors, and paying that to the two outside voters pro rata; and the node's log
# replays to its roots.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. Python 3 runs the custody quorum's
# three local RPC proxies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::price_vote::dev_scenario_stakers_reject_an_honest_quote_and_uphold_a_false_one

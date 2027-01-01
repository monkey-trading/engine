#!/usr/bin/env bash
# Runs the operator's share scenario against an isolated Anvil.
#
# The scenario checks the following:
#
# 1. The operator registry elects a candidate, and the custody watcher mirrors the election into the sequencer.
# 2. A client's losses put the house above the liquidity floor. The close of an epoch credits the candidate a fifth of the
#    distribution and credits the stakers the rest.
# 3. The candidate and a staker each claim through the vault, against the posted root.
# 4. An epoch below the floor pays neither of them.
# 5. The candidate's unclaimed leaf registers and pays through the vault's exit, from the stopped node's public log.
#
# Then, on a fresh Anvil, a second election takes effect halfway through a distribution epoch. The close of that epoch
# credits the outgoing and the incoming candidates about half of the operator's share each, in proportion to their time in
# office. Both parts show in the histories of their accounts, and the vault pays each claim.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
# One at a time: each starts its own Anvil and node.
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --test-threads=1 \
  custody::tests::election_scenario::operator_share::dev_scenario_the_elected_operator_and_a_staker_each_claim_their_share \
  custody::tests::election_scenario::time_in_office::dev_scenario_a_handover_halfway_through_an_epoch_splits_the_operators_share

#!/usr/bin/env bash
# Runs the bond escrow scenario against an isolated Anvil chain.
#
# The operator registry follows a stand-in vault that lists a test dispute contract. An escrow over that vault holds
# challenge bonds at interim values. The scenario checks these outcomes:
#   - A challenger's price bond and availability bond go into escrow.
#   - The price challenge is upheld. The escrow returns its bond, and the prover receives the struck member's
#     slashed self-bond through `Staking`.
#   - The availability challenge is lost. Its bond pays the publisher's gas, and the rest goes to the other winner.
#     The availability bond then doubles.
#   - A call from a contract that the vault does not list is rejected. A contract that the timelock adds afterwards
#     can post.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. It uses no external RPC or keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact \
  custody::tests::election_scenario::bond_escrow::dev_scenario_a_dispute_contract_escrows_bonds_and_pays_its_winners_from_what_it_slashes

#!/usr/bin/env bash
# Runs the bond escrow scenario against an isolated Anvil: the operator registry follows a stand-in vault that names
# a test dispute contract, and an escrow over that vault holds challenge bonds at the interim values. The scenario runs
# no node. It calls the contracts on the chain directly. A challenger's price and availability bonds go into escrow;
# the upheld price challenge has its bond returned and is paid the struck member's slashed self-bond through
# `Staking`, and the lost availability challenge's bond pays the publisher's gas and the rest to the other winner,
# doubling the availability bond. A contract the vault does not name is refused, and a contract the timelock adds
# afterwards posts.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact \
  custody::tests::election_scenario::bond_escrow::dev_scenario_a_dispute_contract_escrows_bonds_and_pays_its_winners_from_what_it_slashes

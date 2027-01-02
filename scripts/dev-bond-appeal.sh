#!/usr/bin/env bash
# Runs the appeal scenario on an isolated Anvil chain with rotation on. The vault's store records its holds. The vault
# lists a PriceVote among its dispute contracts, and the price vote takes its bonds through a bond escrow at the
# interim bonds. The timelock also lists a BondAppeal over the vault and the price vote. The appeal contract gives a
# day to appeal, and takes the price vote's terms of a minute each to commit and reveal, which the scenario warps
# past. A, B and C bond 2,000 MONKEY each. A liveness promotion makes a member's standby key epoch 2's signer, and a
# heartbeat binds that member's assignment under epoch 2. A checkpoint that epoch 2's key signs names that assignment.
# The other two members uphold a price challenge of a quote in it. The challenge strikes epoch 2 and slashes the
# member's whole self-bond. It pays the challenger half and holds the other half. The member appeals the held half on
# the grounds of a vendor error, posting the price bond, and the other two members uphold the appeal. The held half
# returns to the member, and the member claims its bond back. The strike stands, and the challenger keeps its half.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. Python 3 runs the custody quorum's
# three local RPC proxies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::strike::appealed::dev_scenario_a_struck_member_appeals_the_held_half_and_stakers_uphold_it

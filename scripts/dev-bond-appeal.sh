#!/usr/bin/env bash
# Runs the appeal scenario on an isolated Anvil chain with rotation on.
#
# The vault's store records its holds. The vault lists a PriceVote among its dispute contracts, and the price vote takes
# its bonds through a bond escrow at the interim bonds. The timelock also lists a BondAppeal over the vault and the
# price vote. The appeal contract gives one day to appeal. It takes the price vote's terms of one minute each to commit
# and to reveal. The scenario warps the chain's time past those two terms. Members A, B and C bond 2,000 MONKEY each.
#
# The scenario checks these steps in order:
#   1. A liveness promotion makes a member's standby key the signer of epoch 2. A heartbeat binds that member's
#      assignment under epoch 2. A checkpoint that the key of epoch 2 signs names that assignment.
#   2. The other two members uphold a price challenge of a quote in that checkpoint. The challenge strikes epoch 2 and
#      slashes the member's whole self-bond. It pays half of the bond to the challenger and holds the other half.
#   3. The member appeals the held half on the grounds of a vendor error, and posts the price bond. The other two
#      members uphold the appeal.
#   4. The held half returns to the member, and the member claims its bond back. The strike stands, and the challenger
#      keeps its half.
#
# The script needs Anvil, Forge, Cargo and installed Soldeer dependencies. It uses no external RPC and no external keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::strike::appealed::dev_scenario_a_struck_member_appeals_the_held_half_and_stakers_uphold_it

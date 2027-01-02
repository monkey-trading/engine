#!/usr/bin/env bash
# Runs the bug bounty awards dev scenario on an isolated Anvil chain.
#
# The chain's time and the node's test clock are warped together. The scenario runs on the stack of the parameter
# votes scenario. A, B and C register, stake and delegate 40, 30 and 30 thousand MONKEY. A close adopts them as the
# rotation set, and the node posts checkpoints to the vault. The scenario checks these outcomes:
#   - A High award that A proposes and a Low award that B proposes both pass on the `ParameterVote` contract. They
#     apply seven warped days after they are logged, with the High award first in the queue.
#   - C proposes a second vote for the High award, and the set passes it. The engine rejects it when it applies,
#     because the advisory already has an award.
#   - The engine rejects the operator's own award. A fast-path award, and an award at a different amount from its
#     severity's amount, pass on chain and are rejected by the engine.
#   - Each close above the liquidity floor pays the front award 5% of its excess. This payment comes before the
#     operator's share and the stakers' share, and the Low award waits behind it. A close below the floor pays
#     nothing.
#   - The next close finishes the High award and pays the Low award. Each researcher claims the award from the vault
#     with a distribution proof against a posted root.
#   - `/v1/awards` lists the queue and what each award has been paid.
#   - The log replays to its roots.
#   - `engine replay --micro-steps` runs every command again unit by unit. Each approval searches the awards, and each
#     close pays them one award in each unit. The replay reaches the same events, digest and roots.
#
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. It uses no external RPC or keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::bounty_awards::dev_scenario_voted_awards_are_paid_from_closes_first_and_claimed_from_the_vault

#!/usr/bin/env bash
# Runs the MONKEY staking and USDC distributions scenario against an isolated Anvil.
#
# Stakers stake through the Staking contract, and the engine mirrors each stake. An epoch above the liquidity floor pays
# stakers pro rata in USDC. Each claim uses a proof that is read before two later checkpoints post. The claim is rejected
# until the challenge window of the proof's checkpoint has passed. The scenario also checks an unstake through the
# cooldown, and a second epoch below the floor, which pays nothing.
#
# The log counts each deposit and staking event that it mirrors, against the contract that emitted the event. At the end,
# each counter holds the count and the running hash of its contract at its frontier.
#
# Then `engine replay --micro-steps` runs every command again, unit by unit. A close takes one account a unit for its
# reserves and one staker a unit for its credits. The replay checks the events, the digest and the roots.
#
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  checkpoints::staking_scenario::dev_scenario_staking_pays_stakers_above_the_floor_and_nothing_below_it \
  -- --ignored --exact

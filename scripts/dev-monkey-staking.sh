#!/usr/bin/env bash
# Runs the MONKEY staking and USDC distributions scenario against an isolated Anvil: staking
# through the Staking contract mirrored into the engine, an epoch above the liquidity floor paying
# stakers pro-rata in USDC against proofs read before two later checkpoints post, each refused until
# its checkpoint's challenge window has passed, an unstake through the cooldown, and a second epoch
# below the floor paying nothing. The log counts each deposit and staking event it mirrors against the contract that
# emitted it, and at the end every counter holds its contract's count and running hash at its frontier. Then
# `engine replay --micro-steps` runs every command again unit by unit, each close one account a unit for its reserves
# and one staker a unit for its credits, to its events, digest and roots.
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  checkpoints::staking_scenario::dev_scenario_staking_pays_stakers_above_the_floor_and_nothing_below_it \
  -- --ignored --exact

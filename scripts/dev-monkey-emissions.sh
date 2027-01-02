#!/usr/bin/env bash
# Runs the MONKEY emissions scenario against an isolated Anvil.
#
# The scenario checks the following:
# - Fixed ten-minute budgets are allocated pro rata.
# - A period with no losses is cancelled, and no one is credited for it.
# - After a restart past the end of a period, the first command finalises that period.
# - The first halving takes place.
# - Claims mint each entitlement once.
# - A proof is rejected until the challenge window of its checkpoint has passed, and is claimed after two later
#   checkpoints post.
# - A signer that is retired and then reinstalled ends the claims on its roots.
#
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  checkpoints::emissions_scenario::dev_scenario_emissions_share_fixed_budgets_halve_survive_restart_and_claim_once \
  -- --ignored --exact

#!/usr/bin/env bash
# This script runs the launch values scenario against isolated Anvil chains. The scenario has two parts.
#
# The first part runs on one Anvil chain. The vault, the MONKEY minter and its token, the timelock and the staking
# contract deploy from `ops/runbooks/production-deployment.toml` at the values that the file records. The node's
# `InitEmissions` and `InitStaking` checks read them back through its custody quorum. They read the minter's budget
# and start, and the staking contract's epoch and cooldown. The checks accept those values and reject any other
# budget, start, epoch or cooldown.
#
# The second part runs on a second Anvil chain. The rotation contracts deploy beside the vault and the registry from
# the same file. They are the log heads, the seed receiver, the operator schedule at the launch heartbeat rule, the
# parameter vote and the fault proof. The timelock names the schedule in the registry. It also records the vote and
# the fault proof in the schedule's governance record. The node reads the heartbeat rule through its custody quorum
# and accepts it. The node's custody watcher checks these contracts:
#   - the registry's schedule;
#   - the schedule's turn length;
#   - the vote contract's schedule;
#   - the fault proof's vault;
#   - the governance record that names both the vote and the fault proof.
# The watcher then mirrors past the deployment.
#
# The script needs Anvil, Forge, Cargo, Python 3 and the installed Soldeer dependencies. It uses no external RPC and
# no keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  api::admin_tests::launch_scenario::dev_scenario_the_launch_values_deploy_and_the_nodes_initialisations_accept_them \
  -- --ignored --exact
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib \
  custody::tests::election_scenario::launch_schedule::dev_scenario_the_rotation_contracts_deploy_at_the_launch_values_and_the_node_accepts_them \
  -- --ignored --exact --nocapture

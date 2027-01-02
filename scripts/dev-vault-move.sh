#!/usr/bin/env bash
# This script is the dev scenario of the move to a new vault, which applies in protocol version `V90` and later. It
# runs one `engine-node` library test on an isolated Anvil chain. The chain and the node's test clock warp time
# together. The test uses the stack of the parameter votes scenario. In this stack, the accounts A, B and C register,
# stake and delegate 40,000, 30,000 and 30,000 MONKEY. A close then adopts them as the rotation set, and the alpha's
# node posts checkpoints to its vault.
#
# The scenario checks these results:
#   1. A trader's losses earn MONKEY. The trader claims part of it from the minter against the alpha's root. A High
#      award that the rotation set passes is paid in part by a close.
#   2. After the timelock turns rotation off, `engine carry` builds the carry from the alpha's last accepted
#      checkpoint. It rejects a checkpoint from the time when rotation was on.
#   3. The guardian retires the alpha's signer, and one timelock batch moves the registry's custody and MONKEY's
#      minter to a launch vault. The launch node then passes the checks of its start. Its genesis carries every
#      entitlement and every award, and each award is unpaid. The first command after the genesis closes the
#      carried period with no weight. The genesis carries no stake. Instead, the launch node mirrors the events
#      of the staking contract again from the contract's deployment, so that it rebuilds each stake that the alpha
#      held.
#   4. The trader claims the rest of its MONKEY against the launch vault. The minter's total equals the carried
#      entitlement. A new stake is mirrored once, past the carried frontier, and a close pays the carried award
#      from its whole amount.
#   5. The launch log replays and checks against the alpha's log. A carry file whose entitlement is raised by one
#      unit is rejected.
#
# The script prints the size of the carry and the time that the mirror takes to catch up. It needs Anvil, Forge,
# Python 3, Cargo and the installed Soldeer dependencies. It uses no external RPC endpoint and no keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::vault_move::dev_scenario_the_launch_log_carries_monkey_and_awards_and_mirrors_the_stakes_again

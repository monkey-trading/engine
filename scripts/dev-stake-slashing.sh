#!/usr/bin/env bash
# Runs the stake slashing scenario against an isolated Anvil chain.
#
# The operator registry follows a stand-in vault that names a test dispute contract. Holders stake and delegate
# to a registered member, a trader starts an unstake, and rotation turns on. The dispute contract then slashes
# the trader's pending unstake and part of its stake from its reservation. It also slashes the member's whole
# self-bond, which leaves the member unqualified.
#
# The node sets the operator's ML-DSA-65 key, so its log runs the latest protocol version. The custody watcher
# mirrors both slashes into the sequencer. The scenario checks the following:
#   - The account endpoint and `/v1/monkey` show the lower stake.
#   - The next epoch close distributes on the lower stake.
#   - The counts and running hashes of `Staking` and of the registry read back as the engine's definition
#     builds them from their events.
#   - The history of `Staking` gives the trader's weight before the slash.
#   - The log replays.
#
# It needs Anvil, Forge, Python 3, Cargo and installed Soldeer dependencies. It uses no external RPC and no
# keys.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact \
  custody::tests::election_scenario::slashing::dev_scenario_a_dispute_contract_slashes_stake_and_the_engine_follows

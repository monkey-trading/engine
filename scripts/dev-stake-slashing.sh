#!/usr/bin/env bash
# Runs the stake slashing scenario against an isolated Anvil: the operator registry follows a stand-in vault that
# names a test dispute contract. Holders stake and delegate to a registered member, a trader starts an unstake and
# rotation turns on; the dispute contract slashes the trader's pending unstake and part of its stake from its
# reservation, then the member's whole self-bond, which leaves it unqualified. The node names the operator's ML-DSA-65
# key, so its log runs the latest version, and the custody watcher mirrors both slashes into the sequencer: the
# account read and `/v1/monkey` show the lower stake, the next epoch close distributes on it, `Staking`'s and the
# registry's counts and running hashes read back as the engine's definition builds them from their events,
# `Staking`'s history gives the trader's weight before the slash, and the log replays.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact \
  custody::tests::election_scenario::slashing::dev_scenario_a_dispute_contract_slashes_stake_and_the_engine_follows

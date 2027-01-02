#!/usr/bin/env bash
# This script runs the dev scenario for the log watcher's input proofs. Each leg runs on an isolated Anvil chain
# whose vault lists `InputProof` among its dispute contracts.
#
# A node whose mock enclave signs counts its inputs and posts checkpoints. The custody quorum's proxies are paused,
# and the scenario feeds the node's sequencer a log that lies in one of three ways, each on its own chain:
#   1. The log credits a deposit that the vault never took.
#   2. The log counts a later `Staked` event in place of the one that it skips.
#   3. The log leaves out a deposit that is older than the allowed lag.
# The checkpoints that the node signs over the lie go on the vault. Where the node's own checkpoint gates sign none,
# the scenario signs one with the node's key. A watcher runs over a copy of each log, and it names the input proof
# and is configured to prove. The watcher keeps the vault's checkpoints with the input proof, and pages
# `watch_inputs_false`. It then proves the fault, and the vault strikes the epoch.
#
# On a fourth chain, which finalises two blocks behind its head, a reorganisation undoes a deposit that was credited
# while pending. The deposit lands again, and the watcher proves nothing.
#
# The script needs Anvil, Forge, Cargo, Python 3 and the installed Soldeer dependencies. It uses no external RPC and
# no keys. It passes when it prints `PASS: the input proof dev scenario ran in ...`.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
test=custody::tests::election_scenario::inputs::dev_scenario_a_watcher_proves_false_input_counters_and_an_honest_reorganisation_strikes_nothing
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture "$test" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

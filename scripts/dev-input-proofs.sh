#!/usr/bin/env bash
# The log watcher's input proofs, on isolated Anvil chains whose vaults name `InputProof` among their dispute contracts.
# A node whose mock enclave signs counts its inputs and posts checkpoints; with the custody quorum's proxies paused, the
# scenario feeds its sequencer a lying log, once on each of three chains: one crediting a deposit the vault never took,
# one counting a later `Staked` event in place of the one it skipped, and one leaving out a deposit older than the
# allowed lag. The checkpoints the node signs over the lie, or one signed with its key where its own checkpoint gates
# sign none, go on the vault. A watcher over a copy of each log, naming the input proof and configured to prove, keeps
# the vault's checkpoints with the input proof, pages watch_inputs_false, proves the fault, and the vault strikes the
# epoch. On a fourth chain, which finalises two blocks behind its head, a deposit credited while pending is undone by a
# reorganisation and lands again, and the watcher proves nothing.
# Needs Anvil, Forge, Cargo, Python 3 and installed Soldeer dependencies. No external RPC or keys are used. Passes with
# `PASS: the input proof dev scenario ran in ...`.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
test=custody::tests::election_scenario::inputs::dev_scenario_a_watcher_proves_false_input_counters_and_an_honest_reorganisation_strikes_nothing
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture "$test" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

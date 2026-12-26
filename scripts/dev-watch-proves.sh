#!/usr/bin/env bash
# The log watcher's proof, which `scripts/dev-watch.sh` runs as its last leg: on an isolated Anvil chain with rotation
# on, A, B and C bond 2,000 MONKEY each, a liveness promotion makes a member's standby key epoch 2's signer, the node
# runs and posts checkpoints under it, and the node's real prefix at its last seq lands on LogHeads as the turn's
# heartbeat. A watcher configured to prove, over a copy of the node's log, warns watch_balance_low while its account
# holds no ETH and resolves it once funded. A thief holding epoch 2's key posts a checkpoint at that seq over another
# history; the watcher commits to the proof in the next block and strikes from the block after, pages
# watch_proof_submitted, and the vault strikes epoch 2 and pauses. A copier of the submitted proof is paid nothing, and
# once the challenge window has passed the watcher's recipient holds the member's whole self-bond.
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used. Passes with
# `PASS: past the challenge window the watcher settled the reward ...`.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
test=custody::tests::election_scenario::faults::strike::watched::dev_scenario_a_watcher_proves_an_equivocating_signer_and_is_paid
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture "$test" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }

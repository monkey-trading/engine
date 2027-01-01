#!/usr/bin/env bash
# The log watcher's proof, which `scripts/dev-watch.sh` runs as its last leg: on an isolated Anvil chain with rotation
# on, A, B and C bond 2,000 MONKEY each, a liveness promotion makes a member's standby key epoch 2's signer, the node
# runs and posts checkpoints under it, and the node's real prefix at its last seq lands on LogHeads as the turn's
# heartbeat. A watcher configured to prove, over a copy of the node's log, warns watch_balance_low while its account
# holds no ETH and resolves it once funded. A thief holding epoch 2's key posts a checkpoint at that seq over another
# history; the watcher commits to the proof in the next block and strikes from the block after, pages
# watch_proof_submitted, and the vault strikes epoch 2 and pauses. A copier of the submitted proof is paid nothing.
# The fault proof holds half of the member's self-bond for the member's appeal. Once the challenge window has passed,
# the watcher's recipient holds the other half. Then, on a stage of its own, a client hands a watcher a v2 account
# answer that epoch 2's key signed, an answer that gives another prefix at that seq. The watcher passes over a copy
# of it whose ML-DSA half was swapped. The watcher proves the answer against the posted head and strikes epoch 2.
# The fault proof again holds half of the member's self-bond for the member's appeal and keeps the rest as the
# reward. A third stage has a client submit the same kind of answer
# to the watcher's evidence route over TLS. The route rejects the copy with another ML-DSA half, answering 422. It
# accepts the genuine answer, answering 204, and the watcher proves it and strikes as before.
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used. Passes with
# `PASS: handed the client's answer, the watcher proved it ...` after `PASS: past the challenge window ...`, and
# `PASS: submitted the client's answer over HTTPS, the watcher proved it ...` after that.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
tests=(custody::tests::election_scenario::faults::strike::watched::dev_scenario_a_watcher_proves_an_equivocating_signer_and_is_paid
  custody::tests::election_scenario::faults::strike::answered::dev_scenario_a_watcher_strikes_with_an_answer_a_client_hands_it
  custody::tests::election_scenario::faults::strike::submitted::dev_scenario_a_watcher_strikes_with_an_answer_a_client_submits_over_https)
output=$(CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture --test-threads=1 "${tests[@]}" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 3 passed' <<<"$output" || { echo "the dev scenario tests did not all run" >&2; exit 1; }

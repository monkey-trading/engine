#!/usr/bin/env bash
# This script is the proof leg of the log watcher scenario, and `scripts/dev-watch.sh` runs it as its last leg. It runs
# three `engine-node` library tests on an isolated Anvil chain with rotation on. The tests run in sequence, and each
# test uses a stage of its own.
#
# The first test sets up the stage. The members A, B and C each bond 2,000 MONKEY. A liveness promotion makes the
# standby key of one member the signer of epoch 2. The node runs under that key and posts checkpoints. The node's
# real prefix at its last seq lands on `LogHeads` as the turn's heartbeat. The test then checks these results:
#   1. A watcher that is configured to prove works over a copy of the node's log. It warns `watch_balance_low` while
#      its account holds no ETH, and it resolves the warning once the account is funded.
#   2. A thief that holds the key of epoch 2 posts a checkpoint at that seq over another history. The watcher commits
#      to the proof in the next block and strikes from the block after. It raises `watch_proof_submitted`. The vault
#      strikes epoch 2 and pauses.
#   3. A copier of the submitted proof is paid nothing.
#   4. The fault proof holds half of the member's self-bond for the member's appeal. Once the challenge window has
#      passed, the watcher's recipient holds the other half.
#
# In the second test, a client hands the watcher a v2 account answer that the key of epoch 2 signed. The answer gives
# another prefix at that seq. The watcher passes over a copy of the answer whose ML-DSA half was swapped. The watcher
# proves the genuine answer against the posted head and strikes epoch 2. The fault proof holds half of the member's
# self-bond for the member's appeal, and it keeps the other half as the reward.
#
# In the third test, a client submits the same kind of answer to the watcher's evidence route over TLS. The route
# rejects the copy that has another ML-DSA half and answers 422. It accepts the genuine answer and answers 204. The
# watcher then proves the answer and strikes as before.
#
# The script needs Anvil, Forge, Cargo and the installed Soldeer dependencies. It uses no external RPC endpoint and
# no keys. It ends with `PASS: handed the client's answer, the watcher proved it ...` after
# `PASS: past the challenge window ...`, and then with `PASS: submitted the client's answer over HTTPS, the watcher
# proved it ...`.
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

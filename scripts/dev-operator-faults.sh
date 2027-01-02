#!/usr/bin/env bash
# Runs the operator faults scenario on an isolated Anvil chain. It runs two tests.
#
# The first test checks the following:
#
# 1. A, B and C register with standby keys that the vault's signer vouches for. A close adopts them as the rotation set,
#    and a turn is drawn for B.
# 2. The node takes B's turn. The node is the enclave that holds the vault's signing key. Its host stops it, keeps a
#    copy of its log, and lets it sequence on. The host then restarts it from the copy, so that it sequences a second
#    history over the same sequence numbers.
# 3. The enclave's key signs an `engine.log-head.v2` head of each history at one sequence number. Both heads bind B's
#    assignment. The first head lands on `LogHeads` as B's heartbeat. An account with no role submits both heads to the
#    real `FaultProof` contract.
# 4. A head that carries the other head's ML-DSA half is rejected. Its ECDSA half is signed over that pairing, as a
#    forger of the ECDSA key alone would sign it. The first head latches B's assignment, and it does not post with the
#    other half. A pair that uses the other half proves nothing.
# 5. `FaultProven` names B, and the custody watcher mirrors the event.
# 6. The next distribution cuts B's part of the operator's share by the average of the haircut over B's time in office
#    in that epoch. The haircut starts at the penalty. The cut withholds that part, and the withheld part goes to
#    stakers.
# 7. The cut of the next epoch is smaller, because the haircut falls linearly. Once the haircut has decayed, B's next
#    turn is paid whole.
# 8. A promotion moves the vault's signer to a standby key in a new signer epoch. A head that the new key signs, paired
#    with a head of B, proves nothing under either epoch. Two heads that the new key signs for B's assignment name no
#    one, because that assignment left office before the new epoch began.
#
# The second test is the strike scenario. It runs on a vault with a challenge window of one hour:
#
# 1. A withdrawal is paid before any turn runs.
# 2. A liveness promotion makes the standby key of a member the signer of epoch 2, and the node runs under that key.
# 3. A thief who holds that key posts a checkpoint over another history, at a sequence number where the node's log
#    seals a different command.
# 4. A withdrawal against that checkpoint is rejected inside its window.
# 5. A proof that carries only an ECDSA signature strikes epoch 2 and pays nothing. The strike rejects the checkpoints
#    of the epoch and moves the vault's latest checkpoint back. It retires the signer, pauses payments, and promotes
#    the next member in epoch 3. The node then rejects client requests.
# 6. A hybrid proof slashes the whole self-bond of the member of the epoch. The fault proof holds half of the self-bond
#    for the member's appeal. It keeps the other half as the epoch's reward for the prover who committed to it.
# 7. A copier in the next block claims nothing.
# 8. The node resumes under the key of epoch 3, through the rollback that its takeover cut recorded. The paid withdrawal
#    is not paid again.
# 9. Once the first checkpoint of epoch 3 passes its window, the pause lifts and the reward pays the prover.
#
# Needs Anvil, Forge, Cargo, and installed Soldeer dependencies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::dev_scenario_a_member_that_signs_two_histories_has_its_share_cut
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::strike::dev_scenario_an_equivocating_signer_is_struck_and_the_next_member_resumes

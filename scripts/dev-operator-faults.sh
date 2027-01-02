#!/usr/bin/env bash
# Runs the operator faults scenario (#597) on an isolated Anvil chain: A, B and C register with standby
# keys the vault's signer vouches for, a close adopts them, and a turn is drawn for B. The node, the
# enclave holding the vault's signing key, takes B's turn; its host stops it, keeps a copy of its log,
# lets it sequence on, then restarts it from the copy, so it sequences a second history over the same
# seqs. The enclave's key signs an engine.log-head.v2 head of each at one seq, binding B's assignment,
# the first lands on LogHeads as B's heartbeat, and an account with no role submits both to the real
# FaultProof contract.
# It checks: a head carrying the other's ML-DSA half, its ECDSA half signed over that as a forger of the
# ECDSA key alone would, is refused: the first, which latches B's assignment, does not post with it, and
# a pair with it proves nothing; FaultProven names B and the custody watcher mirrors it; the next
# distribution cuts B's part of the operator's share by the haircut's average, starting at the penalty,
# with the withheld part going to stakers; the next epoch's cut is smaller as the haircut falls
# linearly, and once it has decayed B's next turn is paid whole; and after a promotion moves the
# vault's signer to a standby key in a new signer epoch, a head the new key signs paired with B's
# proves nothing under either epoch, and two heads the new key signs for B's assignment, which left
# office before that epoch began, name no one.
# Then the strike scenario, on a vault with an hour's challenge window: a withdrawal is paid before any
# turn runs, a liveness promotion makes a member's standby key epoch 2's signer and the node runs under
# it, and a thief holding that key posts a checkpoint at a seq the node's log seals otherwise. A
# withdrawal against it is rejected inside its window. An ECDSA-only proof strikes epoch 2 and pays
# nothing. The strike rejects the epoch's checkpoints and moves the vault's latest checkpoint back. It
# retires the signer, pauses payments and promotes the next member in epoch 3. The node then rejects
# client requests. A hybrid proof slashes the epoch's member's whole self-bond. The fault proof holds half
# of the self-bond for the member's appeal and keeps the rest as the epoch's reward for its committed
# prover. A copier in the next block claims nothing. The node resumes under epoch 3's key through its
# takeover cut's recorded rollback, and the paid withdrawal is not paid again. Once epoch 3's first
# checkpoint passes its window, the pause lifts and the reward pays the prover.
# Needs Anvil, Forge, Python 3, Cargo, and installed Soldeer dependencies. Python 3 runs the custody
# quorum's three local RPC proxies. No external RPC or keys are used.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::dev_scenario_a_member_that_signs_two_histories_has_its_share_cut
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::faults::strike::dev_scenario_an_equivocating_signer_is_struck_and_the_next_member_resumes

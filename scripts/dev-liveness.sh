#!/usr/bin/env bash
# This script runs the minute-scale liveness scenario on isolated Anvil chains. It runs three tests, one after the
# other, and together they take about forty-five minutes. The script needs Anvil, Forge, Python 3, Cargo and the
# installed Soldeer dependencies. It uses no external RPC and no keys.
#
# Test 1 runs on a chain whose blocks stand in for Arbitrum's. A `ChainArbSys` stand-in is etched at `0x64`, and the
# enclaves' trusted time follows the chain's clock. A, B and C register with standby keys that the vault's signer
# vouches for. A close adopts them, and a turn is drawn. The turn's member is the operator. It runs the real head
# poster and liveness rule, and asks the other members' real member links for their copies. The other members run the
# real liveness caller. The test checks that:
#   1. Heads of version 2 land at the confirmed seqs, and the first head latches the turn. The chain verifies the
#      head's ML-DSA half.
#   2. While the operator's relayer is silenced, the members relay its heads and nothing is promoted.
#   3. Two holds each pass the detection window: a benchmark-sync hold, and then a trusted-time halt in which no
#      enclave gets a sample past the grace. In both, held heads land and nothing is promoted.
#   4. While the chain is paused, the operator stops by its own clock. It resumes on its first read after the pause,
#      and nothing is promoted.
#   5. While the operator's chain reads are blocked, the members witness each slot, and the operator fences before
#      the earliest promotion. The promotion moves the vault's signer to the next member's standby key. The seal of
#      that key opens as the promotion's.
#   6. A reorganisation that removes the promotion reads as unsettled until a block passes it, and then as gone.
#
# Test 2 runs the promotion on real nodes. A, B and C run the node binary's own start as child processes, on a chain
# that runs on true time. The turn in effect is drawn for A. The test runs these steps:
#   1. A holds the turn, and posts heads at the seqs that B and C confirm. A takes a deposit, fills an order and
#      authorizes a withdrawal. A is then killed.
#   2. The callers promote the next member. Its node starts from its copy under its standby key. Every market is in
#      a pre-open window, so the order that the node takes waits. The node takes it within its start budget, which the
#      test prints.
#   3. The promoted member posts its first checkpoint once the promotion is final. The checkpoint carries both halves
#      of the standby key pair that the promotion installed.
#   4. The promoted member vouches for its replacement standby key pair with its own signer pair. Its candidate
#      sends the registration as written, and the registration stores the key's ML-DSA-65 blob.
#   5. The promoted member reissues A's authorization. The authorization pays once, while A's own authorization
#      reverts.
#   6. The log replays across the change of signer.
#
# Test 3 is the strike leg. It runs in the same way as test 2 until the other member follows the promoted one. It then
# checks that:
#   1. The third member's node has its standby key vouched for under the promoted epoch, beside the first.
#   2. A proof shows that the promoted member's key signed two histories.
#   3. The struck member rejects orders.
#   4. The third member, promoted in the strike, starts from its copy cut back to the checkpoint that the promotion
#      fixed. Its notice shows the rollback, and every market is in its pre-open window.
#   5. The first operator starts again as a member and confirms its log. The third member then posts its first
#      checkpoint over the one that the promotion fixed, and its log replays.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$root/contracts" && forge build)

# Each member's node log is in a scratch directory a CI runner discards; with SCENARIO_LOG_DIR set they
# go there, where the job uploads them when it fails.
if [[ -n "${SCENARIO_LOG_DIR:-}" ]]; then
  mkdir -p "$SCENARIO_LOG_DIR"
  export TMPDIR="$SCENARIO_LOG_DIR"
fi
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::liveness::dev_scenario_a_failed_operator_is_promoted_past_within_minutes
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::liveness::promoted::dev_scenario_a_promoted_member_trades_within_its_start_budget
CARGO_INCREMENTAL=0 cargo test --locked --manifest-path "$root/Cargo.toml" -p engine-node --lib -- \
  --ignored --exact --nocapture \
  custody::tests::election_scenario::liveness::promoted::dev_scenario_a_strike_promotes_the_third_member_from_the_checkpoint_it_fixed

#!/usr/bin/env bash
# Runs the replay dispute's proved scenario on a machine that can prove a step.
#
# Such a machine runs Linux on x86_64, with about 64 GiB of memory and many cores, as the SEV-SNP test host
# does. The scenario disputes a false root down to one micro-step. It proves that step with the local prover
# and the release's guest, verifies the proof on a local chain with the deployed `Sp1StepVerifier`, and strikes
# the checkpoint.
#   1. The script builds the guest (`scripts/build-guest.sh`), its host tool `engine-guest`
#      (`scripts/build-guest-host.sh`) and the contracts.
#   2. The script runs the ignored test `replay_dispute::proved` of `engine-node`. The watcher's local prover
#      runs `engine-guest` under GNU time. The test does the following:
#      - On Anvil, the game's verifier is `Sp1StepVerifier`, and the release record names the guest's program
#        hash.
#      - A dev node has a trader lose a round trip, and a checkpoint with a false root over its last command is
#        posted.
#      - The watcher challenges the checkpoint, a liar defends it, and the game narrows to one micro-step of
#        that command.
#      - The watcher proves the step, feeds the proof's transactions to the verifier and decides the game. The
#        checkpoint is struck with its signer.
#      - The same input, proved again, states the same statement.
# The script prints the proof's setup and proving time, its peak memory and the gas of the verifier's
# transactions. It then prints `PASS: the false root at seq <n> was struck by a proof of the release's guest,
# proved twice alike`.
#
# Environment:
#   - REPLAY_PROOF_DIR is the working directory, `target/replay-proof` by default. Its `prover/` directory
#     must be empty.
#   - GUEST_HOST_TARGET_DIR sets the host tool's target directory.
#   - SP1_WORKER_* set SP1's prover workers. The defaults are those of `scripts/dev-guest.sh`, which are one
#     worker of each kind with small buffers.
#
# It needs what `scripts/dev-guest.sh` needs, plus Anvil, Forge, installed Soldeer dependencies and GNU time
# (`/usr/bin/time -v`). The script touches no chain but its own Anvil, no key but the published development
# keys, and no host configuration.
#
# Usage: scripts/dev-replay-proof.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root="$(pwd)"
work="${REPLAY_PROOF_DIR:-$root/target/replay-proof}"
mkdir -p "$work"
work="$(cd "$work" && pwd)"
if [[ -n "$(ls -A "$work/prover" 2>/dev/null)" ]]; then
  echo "dev-replay-proof: $work/prover is not empty: give a new REPLAY_PROOF_DIR" >&2
  exit 1
fi
/usr/bin/time -v true 2>/dev/null || { echo "dev-replay-proof: the proof is timed with GNU time, /usr/bin/time -v" >&2; exit 1; }

echo "==> building the guest, engine-guest and the contracts"
./scripts/build-guest.sh "$work/guest"
host_target="${GUEST_HOST_TARGET_DIR:-$work/host-target}"
./scripts/build-guest-host.sh "$host_target"
(cd contracts && forge build)

# The prover runs engine-guest through this wrapper, so each command's log ends with GNU time's figures.
wrapper="$work/engine-guest"
printf '#!/bin/sh\nexec /usr/bin/time -v %q "$@"\n' "$host_target/release/engine-guest" > "$wrapper"
chmod +x "$wrapper"
: "${SP1_WORKER_NUM_CORE_WORKERS:=1}" "${SP1_WORKER_CORE_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_SPLICING_WORKERS:=1}"
: "${SP1_WORKER_SPLICING_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_RECURSION_PROVER_WORKERS:=1}"
: "${SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE:=1}"
export SP1_WORKER_NUM_CORE_WORKERS SP1_WORKER_CORE_BUFFER_SIZE SP1_WORKER_NUM_SPLICING_WORKERS \
  SP1_WORKER_SPLICING_BUFFER_SIZE SP1_WORKER_NUM_RECURSION_PROVER_WORKERS SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE

echo "==> the proved scenario"
proved=custody::tests::election_scenario::replay_dispute::proved::dev_scenario_a_false_root_is_struck_with_a_proof_of_the_releases_guest
output=$(REPLAY_PROOF_ENGINE_GUEST="$wrapper" REPLAY_PROOF_GUEST="$work/guest/engine-guest" REPLAY_PROOF_WORK="$work/prover" \
  CARGO_INCREMENTAL=0 cargo test --locked -p engine-node --lib -- --ignored --exact --nocapture --test-threads=1 "$proved" \
  2>&1) || { echo "$output"; exit 1; }
echo "$output"
# Fails the script when the test was renamed or moved. A filter that matches no test
# would otherwise run nothing and pass.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the proved scenario did not run" >&2; exit 1; }

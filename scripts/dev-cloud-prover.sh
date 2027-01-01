#!/usr/bin/env bash
# Runs the replay dispute's proved scenario with the cloud prover.
#
# The scenario needs a machine that can prove a step and runs Docker, such as the SEV-SNP test host. A false root is
# disputed down to one micro-step, and the watcher proves that step on the cloud backend. The script:
#   1. Builds the guest with `scripts/build-guest.sh` and the prover image from the checkout's commit with
#      `scripts/build-prover-image.sh`, and loads the image into Docker.
#   2. Runs `scripts/dev-replay-proof.sh` with `REPLAY_PROOF_CLOUD_IMAGE` set to the image. The watcher then proves on
#      a loopback stand-in for the cloud's APIs. The stand-in's instances run the instance's startup script with the
#      local Docker. The scenario checks these outcomes:
#      - The stand-in rejects the GPU machine type once for each proof, because its instances have no GPU. Each proof
#        then falls back to the CPU machine type.
#      - The instance proves the step with the image, cuts the proof into its parts and uploads them.
#      - The watcher deletes the instance, reads the parts back, feeds them to the deployed `Sp1StepVerifier` and
#        decides the game.
#      - The same input, proved again on another instance, states the same statement, and no instance is left
#        running.
#
# The script prints `PASS: each proof fell back from the GPU type to the CPU type, and no instance is left running`
# before the proved scenario's own `PASS` line.
#
# Environment:
#   - `REPLAY_PROOF_DIR` is the working directory. It defaults to `target/cloud-prover`. Its `prover/` directory must
#     be empty. The prover image's containers write their files there as root, so removing the directory afterwards
#     takes `sudo`.
#
# Needs what `scripts/dev-replay-proof.sh` and `scripts/build-prover-image.sh` need, and Docker. The script does not
# touch a cloud. The stand-in serves every cloud call on loopback, and no instance starts anywhere but in the local
# Docker.
#
# Usage: scripts/dev-cloud-prover.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
work="${REPLAY_PROOF_DIR:-$(pwd)/target/cloud-prover}"
mkdir -p "$work"
work="$(cd "$work" && pwd)"
docker info > /dev/null || { echo "dev-cloud-prover: needs a running Docker" >&2; exit 1; }

echo "==> building the guest and the prover image"
./scripts/build-guest.sh "$work/guest"
./scripts/build-prover-image.sh "$work/guest/engine-guest" "$work/image"
docker load -i "$work/image/engine-prover.tar" | tee "$work/image/load.log"
image=$(sed -n 's/^Loaded image: //p' "$work/image/load.log" | tail -1)
[[ -n "$image" ]] || { echo "dev-cloud-prover: docker load named no image" >&2; exit 1; }

echo "==> the proved scenario on the cloud backend, with $image"
REPLAY_PROOF_DIR="$work" REPLAY_PROOF_CLOUD_IMAGE="$image" exec ./scripts/dev-replay-proof.sh

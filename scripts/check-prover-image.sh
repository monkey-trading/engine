#!/usr/bin/env bash
# Checks the replay dispute's prover image by running it. <guest-dir> holds the image's archive, `engine-prover.tar`,
# the image's digest, `engine-prover.digest`, and the guest's program hash, `engine-guest.program`, as the
# `build-guest` action writes them. <inputs-dir> holds step inputs, each beside its native statement, as
# `engine guest-inputs` or engine-core's `guest_inputs` example writes them. The script:
#   1. loads the image, and checks that its guest's program hash is the one in `engine-guest.program`;
#   2. checks that every input has its native statement beside it, runs every input in SP1's executor inside the
#      image, and holds each to its native statement;
#   3. checks that `prove` in the image rejects another release's program before any prover starts;
#   4. checks that `prove` also rejects, before any prover starts, an input that specifies another release;
#   5. with PROVER_IMAGE_PROVE=<input>, proves that input on the CPU inside the image. The proof's statement must
#      equal the native statement, and `verify` in the image must accept the proof under the program hash and the
#      release.
#
# The image's prover settings run one worker of each kind. At those settings, the proof in step 5 of a 12.2
# million-cycle guest step from the budget tests peaked at 37.4 GiB of the container's memory. The caller may set other
# `SP1_WORKER_*` values, which the script passes on. Steps 1 to 4 need a few GiB. Each container gets the machine's
# shared memory (`--ipc=host`), because SP1's executor stores the guest's memory there.
#
# Passes with `PASS: the prover image ran every input and rejected another release's program and input`, or with
# PROVER_IMAGE_PROVE `PASS: the prover image proved <input> and verified the proof under its program`. It writes its
# files into <inputs-dir>, and removes the image it loaded when it exits.
#
# Needs Docker, which runs the image for linux/amd64, and xxd.
#
# Usage: scripts/check-prover-image.sh <guest-dir> <inputs-dir>
set -euo pipefail
guest=${1:?usage: check-prover-image.sh <guest-dir> <inputs-dir>}
inputs=${2:?usage: check-prover-image.sh <guest-dir> <inputs-dir>}
guest=$(cd "$guest" && pwd)
inputs=$(cd "$inputs" && pwd)
digest=$(cat "$guest/engine-prover.digest")
program=$(cat "$guest/engine-guest.program")

# The archive names its image `engine-prover`, so `docker load` prints that name, or the image's ID for an archive
# that names none. The script runs the image by whichever `docker load` prints.
loaded=$(docker load -q -i "$guest/engine-prover.tar" | sed -n 's/^Loaded image ID: //p; s/^Loaded image: //p' | tail -n 1)
[[ -n "$loaded" ]] || { echo "check-prover-image: docker load printed no image" >&2; exit 1; }
trap 'docker image rm "$loaded" > /dev/null 2>&1 || true' EXIT
run() { docker run --rm --platform linux/amd64 --ipc=host -v "$inputs:/work" "$@"; }
echo "==> the image $digest, loaded as $loaded"

echo "==> 1. the guest's program hash"
held=$(run --entrypoint engine-guest "$loaded" program /prover/engine-guest)
[[ "$held" == "$program" ]] || { echo "the image's guest is $held, not $program" >&2; exit 1; }

echo "==> 2. every input in SP1's executor inside the image"
names=()
for input in "$inputs"/*.input; do
  [[ -f "$input.statement" ]] || { echo "$input has no native statement beside it" >&2; exit 1; }
  names+=("$(basename "$input")")
done
[[ -e "$inputs/${names[0]}" ]] || { echo "no input in $inputs" >&2; exit 1; }
run --entrypoint engine-guest "$loaded" execute /prover/engine-guest "${names[@]}"

# A statement contains the release in its fourth 32-byte word, at byte offset 96. The script reads it from the
# statement of the input that step 5 proves, or from the first input when step 5 does not run.
first=${PROVER_IMAGE_PROVE:-${names[0]}}
[[ -f "$inputs/$first.statement" ]] || { echo "no input $first in $inputs" >&2; exit 1; }
release=0x$(xxd -p -s 96 -l 32 -c 32 "$inputs/$first.statement")
other_program="0x$(printf '%064x' 1)"
other_release="0x$(printf '%064x' 2)"
[[ "$other_release" != "$release" ]] || other_release="0x$(printf '%064x' 3)"

echo "==> 3. another release's program, rejected before any prover starts"
if run "$loaded" "$first" rejected.proof --program "$other_program" 2> "$inputs/rejected"; then
  echo "the image proved under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$inputs/rejected" || { cat "$inputs/rejected"; exit 1; }

echo "==> 4. an input that specifies another release, rejected before any prover starts"
if run "$loaded" "$first" rejected.proof --program "$program" --release "$other_release" 2> "$inputs/rejected"; then
  echo "the image proved an input of another release" >&2; exit 1
fi
grep -q "the checkpoint binds $other_release" "$inputs/rejected" || { cat "$inputs/rejected"; exit 1; }
rm -f "$inputs/rejected"

if [[ -z "${PROVER_IMAGE_PROVE:-}" ]]; then
  echo "PASS: the prover image ran every input and rejected another release's program and input"
  exit 0
fi

echo "==> 5. $first proved on the CPU inside the image, and verified under its program"
workers=()
while read -r setting; do workers+=(-e "$setting"); done < <(env | grep '^SP1_WORKER_' || true)
proof="${first%.input}.proof"
run ${workers[@]+"${workers[@]}"} "$loaded" "$first" "$proof" --program "$program" --release "$release"
cmp "$inputs/$proof.statement" "$inputs/$first.statement" \
  || { echo "the proof of $first states other than its native statement" >&2; exit 1; }
run --entrypoint engine-guest "$loaded" verify /prover/engine-guest "$proof" --program "$program" \
  --release "$release" --statement "$first.statement"
echo "PASS: the prover image proved $first and verified the proof under its program"

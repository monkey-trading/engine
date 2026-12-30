#!/usr/bin/env bash
# The replay dispute guest's dev scenario, on a dev node on deterministic time with isolated temporary state:
#   1. builds the guest for SP1's target (`scripts/build-guest.sh`), its host (`guest/host`), and prints the guest's
#      program hash;
#   2. a dev node, its keys sealed for a release under the mock TEE, trades BTC, and every checkpoint its log holds
#      binds that release;
#   3. `engine guest-inputs` writes the guest's input for the first micro-step of each kind of the log, each beside its
#      statement computed natively, and the guest runs on each in SP1's executor to that statement; the guest is
#      refused under another release's program. `prove` rejects another release's program before any prover starts.
#      It also rejects, before any prover starts, an input that specifies another release;
#   4. the guest proves the three micro-steps the dev node names, an order's dispatch, a price's and the unit that
#      halts the order, under the program hash and the release that the checkpoint binds. Each proof's statement file,
#      which `prove` writes beside the proof, must equal the native statement. Each proof is then verified natively
#      under the program hash and the release;
#   5. a proof checked against another release's program, or against another release, is refused.
# GUEST_PROOF_DIR keeps the proofs, each `<seq>-<unit>-<kind>.proof` beside its input and statement, with the ELF and
# its program hash. With GUEST_PROVE=0 it runs the guest on every input but proves none (steps 4 and 5): a compressed
# proof needs more memory than a small machine or a CI runner holds. SP1's prover reads its worker settings from the environment
# (`SP1_WORKER_*`); the defaults below hold one worker of each kind and small buffers.
# Passes with `PASS: the guest proved and verified three micro-steps of a dev node's log under its release's program`,
# or with GUEST_PROVE=0 `PASS: the guest ran every kind of micro-step of a dev node's log to its native statement`.
#
# Needs Cargo, curl and rustup with the image's pinned toolchain (`scripts/build-guest.sh`).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root="$(pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
prove="${GUEST_PROVE:-1}"

echo "==> 1. the guest, its host and its program hash"
./scripts/build-guest.sh "$work/guest"
host_target="${GUEST_HOST_TARGET_DIR:-$root/target/guest-host}"
./scripts/build-guest-host.sh "$host_target"
host="$host_target/release/engine-guest"
elf="$work/guest/engine-guest"
program="$("$host" program "$elf")"
echo "    the guest's program hash: $program"

echo "==> 2. a dev node's log, its checkpoints binding its release"
test=api::access_tests::guest_scenario::dev_scenario_a_dev_nodes_log_whose_checkpoints_bind_its_release
output=$(GUEST_SCENARIO_DIR="$work/node" cargo test -p engine-node --lib --locked "$test" -- --exact --nocapture \
  2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev node's scenario test did not run" >&2; exit 1; }
release="$(cat "$work/node/release")"

echo "==> 3. each kind's input, run in SP1's executor to its native statement"
cargo run -p engine-node --locked -- guest-inputs --log "$work/node/log" --each-kind --out "$work/inputs"
"$host" execute "$elf" "$work"/inputs/*.input
# The program check runs before any proof is read, so it needs none.
other_program="0x$(printf '%064x' 1)"
if "$host" verify "$elf" "$work/no.proof" --program "$other_program" 2> "$work/refused"; then
  echo "the guest verified under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
# `prove` checks the program and the input's release before any prover starts, so its refusals need no proof either.
kinds=("$work"/inputs/*.input)
if "$host" prove "$elf" "${kinds[0]}" "$work/no.proof" --program "$other_program" 2> "$work/refused"; then
  echo "the guest proved under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
other_release="0x$(printf '%064x' 2)"
if "$host" prove "$elf" "${kinds[0]}" "$work/no.proof" --program "$program" --release "$other_release" \
  2> "$work/refused"; then
  echo "the guest proved an input of another release" >&2; exit 1
fi
grep -q "the checkpoint binds $other_release" "$work/refused" || { cat "$work/refused"; exit 1; }

if [[ "$prove" == 0 ]]; then
  echo "PASS: the guest ran every kind of micro-step of a dev node's log to its native statement"
  exit 0
fi

echo "==> 4. three micro-steps proved on the CPU and verified under the release's program"
: "${SP1_WORKER_NUM_CORE_WORKERS:=1}" "${SP1_WORKER_CORE_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_SPLICING_WORKERS:=1}"
: "${SP1_WORKER_SPLICING_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_RECURSION_PROVER_WORKERS:=1}"
: "${SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE:=1}"
export SP1_WORKER_NUM_CORE_WORKERS SP1_WORKER_CORE_BUFFER_SIZE SP1_WORKER_NUM_SPLICING_WORKERS \
  SP1_WORKER_SPLICING_BUFFER_SIZE SP1_WORKER_NUM_RECURSION_PROVER_WORKERS SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE
steps=()
while read -r step; do steps+=(--at "$step"); done < "$work/node/steps"
[[ ${#steps[@]} == 6 ]] || { echo "the dev node named ${#steps[@]} arguments, not three steps" >&2; exit 1; }
cargo run -p engine-node --locked -- guest-inputs --log "$work/node/log" "${steps[@]}" --out "$work/named"
inputs=("$work"/named/*.input)
[[ ${#inputs[@]} == 3 ]] || { echo "guest-inputs wrote ${#inputs[@]} inputs for three steps" >&2; exit 1; }
proved=()
for input in "${inputs[@]}"; do
  proof="${input%.input}.proof"
  "$host" prove "$elf" "$input" "$proof" --program "$program" --release "$release"
  cmp "$proof.statement" "$input.statement" || { echo "the proof of $input states other than its native statement" >&2; exit 1; }
  "$host" verify "$elf" "$proof" --program "$program" --release "$release" --statement "$input.statement"
  proved+=("$proof")
done
if [[ -n "${GUEST_PROOF_DIR:-}" ]]; then
  # The proofs, each beside its input and statement, with the guest and its program hash, for a verifier's tests.
  mkdir -p "$GUEST_PROOF_DIR"
  cp "$work"/named/* "$elf" "$GUEST_PROOF_DIR"/
  echo "$program" > "$GUEST_PROOF_DIR/engine-guest.program"
  echo "    the proofs are in $GUEST_PROOF_DIR"
fi

echo "==> 5. a proof against another release's program, or another release, is refused"
if "$host" verify "$elf" "${proved[0]}" --program "$other_program" 2> "$work/refused"; then
  echo "a proof verified under another release's program" >&2; exit 1
fi
grep -q "not $other_program, the one the release records" "$work/refused" || { cat "$work/refused"; exit 1; }
if "$host" verify "$elf" "${proved[0]}" --program "$program" --release "$other_release" 2> "$work/refused"; then
  echo "a proof verified for a checkpoint of another release" >&2; exit 1
fi
grep -q "the checkpoint binds $other_release" "$work/refused" || { cat "$work/refused"; exit 1; }
echo "PASS: the guest proved and verified three micro-steps of a dev node's log under its release's program"

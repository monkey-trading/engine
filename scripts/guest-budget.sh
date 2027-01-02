#!/usr/bin/env bash
# This script measures the replay dispute guest's per-step budget on the SEV-SNP host, which is Linux on x86_64 with 24
# cores and about 93 GiB of memory. It reports what the most expensive micro-step costs in SP1 cycles, in proving time
# and in memory. It compares the cycles with a budget of 250 million cycles and a design target of 125 million cycles.
# At 12,000 to 16,000 cycles a second, the budget takes under 6 hours to prove.
#
# The script runs these steps:
#   1. It builds the guest and its host tool with `scripts/build-guest.sh` and `scripts/build-guest-host.sh`.
#   2. It writes the inputs with the ignored `guest_budget` tests of `engine-core`, which it runs in release. Each input
#      is in one of these directories of `<out dir>/inputs/`:
#      - `fixed/` holds the worst fixed part, which every witness carries. The input is the first unit of a `Tick` on a
#        state with 256 markets at every size cap and a pending listing notice on each market. The state also has binary
#        strikes up to the engine's cap. Each part of the remaining state that has a leaf of its own is filled to its
#        caps.
#      - `scales/` holds the same unit with those parts filled to a quarter, a half, all and twice the entries
#        that their caps allow. It holds each under the latest protocol version and under `V122`, in which the
#        remaining-state leaf holds the parts. It also holds units of a `Tick` on the state with the parts at
#        their caps:
#          - `units/` holds the units of a `Tick` at which every restriction lapses. `units-one/` holds the units of a
#            `Tick` at which one restriction lapses.
#          - `units-v126/` holds the same units under `V126`, in which each market's bounds leaf holds its pending
#            listing notice. `units-without-notices/` holds them under the latest version, with no pending notice.
#          - `bounds-*/` holds the units of three commands that read a market's bounds but not its pending listing
#            notice, under the latest version and under `V126`.
#        The script executes these inputs and never proves them.
#      - `families/` holds the same state with two families. Each family is an owner and ten sub-accounts. Each account
#        has a position in every market and bets. The volume tier's 250 order slots are taken by levels on up to half
#        of them and by resting orders on the rest. The unit has two lists, one naming each family.
#      - `active/<case>/` holds units of that state for an account that has a position in every open market, hedged
#        within the offset groups of the state's equity markets. The cases are an order, a crash that closes
#        out an account of a family, and a rollover. Each case has the first unit and the unit that reads the most
#        entries of each kind.
#      - `kinds/<case>/` holds the first unit of each kind of micro-step, and the unit of each kind that reads the most
#        entries. The cases are an order, a crash, the close of an emission period, the close of a staking epoch and a
#        rollover. They run on the launch book of `GUEST_BUDGET_ACCOUNTS` accounts.
#   3. It executes the guest on each input in SP1's executor, which gives the cycles (`<out dir>/results.jsonl`). It
#      then proves the most expensive inputs in compressed form, one at a time under `/usr/bin/time -v`
#      (`<out dir>/proofs.jsonl`).
#   4. It prints a table with one row for each input: its cycles, proving wall time, CPU time, peak memory, proof size,
#      cycles for each wall second, and verdict.
#
# Read the table as follows. Every step pays the `fixed` cost, whatever it does. The `families` cycles less the `fixed`
# cycles are what two families add. An `active` input is a unit of the capped state, for an account that has a position
# in every market. A `kinds` input is a unit of the launch book, which lists 34 markets and not 256. It therefore
# samples the shape of each kind, and it sets no limit on the capped state. The verdict is `within target` at or under
# 125 million cycles, `within budget` at or under 250 million cycles, and `OVER BUDGET` above that. Cycles for each
# wall second are the prover's speed on this host with the worker settings below. The 6-hour proving time of the budget
# rests on that speed.
#
# Every input is executed. Proving all of them would take days, so the script proves `fixed`, `families` and the
# `GUEST_BUDGET_PROVE_TOP` (8 by default) `active` and `kinds` units that have the most cycles. A proof's time follows
# its cycles.
#
# Environment:
#   - `GUEST_BUDGET_PROVE=0` executes the inputs and proves none, so the table shows `-` in its proving, time and
#     memory columns.
#   - `GUEST_BUDGET_ACCOUNTS` sets the size of the launch book. It is 100,000 by default.
#   - `GUEST_BUDGET_SCALE` is a percentage. It shrinks the fixed part and the families, for a check on a small machine.
#   - `GUEST_HOST_TARGET_DIR` sets the host tool's target directory.
#   - SP1's prover reads its worker settings from `SP1_WORKER_*`. They default to the values that `scripts/dev-guest.sh`
#     uses, which are one worker of each kind and small buffers. Set them for the host's 24 cores to measure its speed.
#     A compressed proof needs about 28 GiB of memory with the defaults.
#
# The script needs what `scripts/dev-guest.sh` needs, and also `jq`, `column` and GNU time (`/usr/bin/time -v`) for the
# proofs. It does not touch a chain, a key or the host's configuration.
#
# Usage: scripts/guest-budget.sh [out dir]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root="$(pwd)"
out="${1:-$root/target/guest-budget}"
accounts="${GUEST_BUDGET_ACCOUNTS:-100000}"
prove="${GUEST_BUDGET_PROVE:-1}"
budget=250000000
target=125000000
if [[ "$prove" != 0 ]]; then
  /usr/bin/time -v true 2>/dev/null || { echo "guest-budget: proofs are timed with GNU time, /usr/bin/time -v" >&2; exit 1; }
fi
mkdir -p "$out"
out="$(cd "$out" && pwd)"
if [[ -n "$(ls -A "$out/inputs" 2>/dev/null)" ]]; then
  echo "guest-budget: $out/inputs is not empty: give a new directory" >&2
  exit 1
fi

echo "==> 1. the guest and its host tool"
./scripts/build-guest.sh "$out/guest"
host_target="${GUEST_HOST_TARGET_DIR:-$root/target/guest-host}"
./scripts/build-guest-host.sh "$host_target"
host="$host_target/release/engine-guest"
elf="$out/guest/engine-guest"
program="$("$host" program "$elf")"

echo "==> 2. the inputs, on a launch book of $accounts accounts"
GUEST_BUDGET_DIR="$out/inputs" GUEST_BUDGET_ACCOUNTS="$accounts" \
  cargo test --release -p engine-core --test guest_budget --locked -- --ignored --nocapture --test-threads=1
mapfile -t inputs < <(find "$out/inputs" -name '*.input' | sort)
[[ "${#inputs[@]}" -gt 0 ]] || { echo "guest-budget: the tests wrote no input" >&2; exit 1; }

: "${SP1_WORKER_NUM_CORE_WORKERS:=1}" "${SP1_WORKER_CORE_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_SPLICING_WORKERS:=1}"
: "${SP1_WORKER_SPLICING_BUFFER_SIZE:=1}" "${SP1_WORKER_NUM_RECURSION_PROVER_WORKERS:=1}"
: "${SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE:=1}"
export SP1_WORKER_NUM_CORE_WORKERS SP1_WORKER_CORE_BUFFER_SIZE SP1_WORKER_NUM_SPLICING_WORKERS \
  SP1_WORKER_SPLICING_BUFFER_SIZE SP1_WORKER_NUM_RECURSION_PROVER_WORKERS SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE

# Converts a GNU time elapsed field, in the form `h:mm:ss` or `m:ss.ss`, to seconds.
seconds() { awk -F: '{ t = 0; for (i = 1; i <= NF; i++) t = t * 60 + $i; print t }' <<<"$1"; }

echo "==> 3. each input executed in SP1's executor"
results="$out/results.jsonl"
proofs="$out/proofs.jsonl"
: >"$results"
: >"$proofs"
failed=0
for input in "${inputs[@]}"; do
  name="${input#"$out/inputs/"}"
  base="$(basename "$input" .input)"
  case "$name" in
    kinds/*) kind="$(cut -d/ -f2 <<<"$name"):${base##*-}" ;;
    active/*) kind="active:$(cut -d/ -f2 <<<"$name"):${base##*-}" ;;
    *) kind="${name%%/*}" ;;
  esac
  echo "--- $name"
  if ! run="$("$host" execute "$elf" "$input")"; then
    echo "$run"
    failed=1
    jq -cn --arg input "$name" --arg kind "$kind" '{input: $input, kind: $kind, refused: true}' >>"$results"
    continue
  fi
  echo "$run"
  jq -c --arg input "$name" --arg kind "$kind" \
    '{input: $input, kind: $kind, cycles: .cycles, execute_s: .execute_s, weights: .statement.weights}' <<<"$run" >>"$results"
done

if [[ "$prove" != 0 ]]; then
  # The inputs to prove are `fixed`, `families`, and the `active` and `kinds` inputs with the most cycles, up to `top`.
  # Proving every unit would take days, and a unit's proving time follows its cycles.
  top="${GUEST_BUDGET_PROVE_TOP:-8}"
  mapfile -t chosen < <(jq -rs --argjson top "$top" '
    map(select(.cycles)) as $ran
    | ($ran | map(select(.kind == "fixed" or .kind == "families")) | map(.input))
      + ($ran | map(select(.kind != "fixed" and .kind != "families" and .kind != "scales")) | sort_by(-.cycles)
        | .[:$top] | map(.input))
    | .[]' "$results")
  echo "==> 3b. ${#chosen[@]} inputs proved, one at a time"
  for name in "${chosen[@]}"; do
    echo "--- $name"
    proof="$out/proof"
    timing="$out/time"
    proved="$(/usr/bin/time -v -o "$timing" "$host" prove "$elf" "$out/inputs/$name" "$proof" --program "$program")"
    echo "$proved"
    wall="$(seconds "$(sed -n 's/.*Elapsed (wall clock) time.*: //p' "$timing")")"
    cpu="$(awk -F': ' '/User time|System time/ { t += $2 } END { print t }' "$timing")"
    peak="$(awk -F': ' '/Maximum resident set size/ { print $2 }' "$timing")"
    jq -cn --arg input "$name" --argjson wall "$wall" --argjson cpu "$cpu" --argjson peak "$peak" --argjson p "$proved" \
      '{input: $input, prove_wall_s: $wall, cpu_s: $cpu, peak_kib: $peak, prove_s: $p.prove_s, proof_bytes: $p.proof_bytes}' \
      >>"$proofs"
    rm -f "$proof" "$proof.statement" "$timing"
  done
fi

echo "==> 4. the table, the most cycles first ($results, $proofs)"
jq -rs --argjson budget "$budget" --argjson target "$target" '
  def verdict: if .cycles <= $target then "within target" elif .cycles <= $budget then "within budget" else "OVER BUDGET" end;
  def mib: if .peak_kib then (.peak_kib / 1024 | floor | tostring) + " MiB" else "-" end;
  (map(select(.prove_wall_s)) | INDEX(.input)) as $proved
  | map(select(.prove_wall_s | not)) | sort_by(-(.cycles // 0))[]
  | . + ($proved[.input] // {})
  | [.input, .kind, (.cycles // "refused" | tostring), (.prove_wall_s // "-" | tostring), (.cpu_s // "-" | tostring), mib,
     (.proof_bytes // "-" | tostring), (if .prove_wall_s then (.cycles / .prove_wall_s | floor | tostring) else "-" end),
     (if .cycles then verdict else "refused" end)]
  | @tsv' "$results" "$proofs" |
  { printf 'input\tkind\tcycles\tprove_wall_s\tcpu_s\tpeak_memory\tproof_bytes\tcycles_per_s\tverdict\n'; cat; } |
  column -t -s "$(printf '\t')"
if [[ "$failed" != 0 ]]; then
  echo "guest-budget: the guest refused an input, or stated other than its native statement" >&2
  exit 1
fi

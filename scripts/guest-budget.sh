#!/usr/bin/env bash
# Measures the replay dispute guest's per-step budget, on the SEV-SNP host (Linux on x86_64, 24 cores, about 93 GiB):
# what the most expensive micro-step costs in SP1 cycles, in proving time and in memory, against the 250 million-cycle
# budget and the 125 million-cycle design target (6 hours at 12,000 to 16,000 cycles a second).
#   1. builds the guest and its host tool (`scripts/build-guest.sh`, `scripts/build-guest-host.sh`);
#   2. writes the inputs with engine-core's ignored `guest_budget` tests, in release:
#      - `fixed/`, the worst fixed part, a `Tick`'s first unit on a state with 256 markets at every size cap, a pending
#        notice on each, and binary strikes up to the engine's cap, which every witness carries. Each part of the
#        remaining state that has a leaf of its own is filled to its caps;
#      - `scales/`, the same unit with those parts at a quarter, a half, all and twice the entries their caps allow,
#        under the latest version and under `V122`, whose remaining-state leaf holds them. It also holds units of a
#        `Tick` on the state with those parts at their caps. Every restriction lapses at that `Tick` in `units/`, and
#        one does in `units-one/`. The same units are in `units-v126/` under `V126`, whose bounds leaves hold the
#        pending listing notices. They are also in `units-without-notices/`, under the latest version with no pending
#        notice. The units of three commands that read a market's bounds but not its pending notice are in
#        `bounds-*/`, under the latest version and `V126`. These inputs are executed and never proved;
#      - `families/`, the same state and two families of an owner and ten sub-accounts, each account holding every
#        market and bets, and its tier's 250 order slots taken by levels on up to half and resting orders on the rest,
#        in a unit whose two lists name one family each;
#      - `active/<case>/`, on that state, the first unit and the unit that reads the most entries of each kind of an
#        order, a crash that closes a family's account out and a rollover, for an account holding a position in every
#        open market, hedged within the offset groups that name the state's equity markets;
#      - `kinds/<case>/`, the first unit of each kind of micro-step, and the unit of each kind that reads the most
#        entries, of an order, a crash, the close of an emission period, the close of a staking epoch and a rollover,
#        on the launch book of GUEST_BUDGET_ACCOUNTS accounts;
#   3. runs the guest on each input in SP1's executor for its cycles (<out dir>/results.jsonl), then proves the most
#      expensive ones, compressed, one at a time under `/usr/bin/time -v` (<out dir>/proofs.jsonl);
#   4. prints a table of each input's cycles, prove wall time, CPU time, peak memory, proof size, cycles per wall second
#      and its verdict.
#
# Reading it: a step pays `fixed` whatever it does, `families` less `fixed` is what two families add, and an `active`
# input is a unit of the capped state for an account holding every market. A `kinds` input is a unit of the launch book,
# which lists 34 markets, not 256, so it samples each kind's shape and bounds nothing on the capped state. A verdict
# is `within target` at or under
# 125 million cycles, `within budget` at or under 250 million and `OVER BUDGET` above. Cycles per wall second is the
# prover's speed on this host with the worker settings below, which is what the 6 hours at launch scale rest on.
#
# Every input is executed. Proving them all would take days, so the proofs are of `fixed`, `families` and the
# GUEST_BUDGET_PROVE_TOP (8) `active` and `kinds` units with the most cycles, a proof's time following its cycles.
#
# Environment: GUEST_BUDGET_PROVE=0 only executes (no proof, no memory or time columns); GUEST_BUDGET_ACCOUNTS sizes the
# launch book (100,000); GUEST_BUDGET_SCALE (per cent) shrinks the fixed part and the families for a check on a small
# machine; GUEST_HOST_TARGET_DIR sets the host tool's target directory. SP1's prover reads its worker settings from
# SP1_WORKER_*, which default as `scripts/dev-guest.sh` has them, one worker of each kind and small buffers; set them
# for the host's 24 cores to measure its speed. A compressed proof needs about 28 GiB with those defaults.
#
# Needs what `scripts/dev-guest.sh` needs, jq, column and GNU time (`/usr/bin/time -v`) for proofs. Nothing here
# touches a chain, a key or the host's configuration.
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

# Seconds in a GNU time elapsed field, `h:mm:ss` or `m:ss.ss`.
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
  # The worst fixed part and the worst families, and the kinds whose units cost most: proving every kind's unit would
  # take days, and a unit's proving time follows its cycles.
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

#!/bin/sh
# Executes every witness in a directory in each zkVM's executor and writes one JSON line per witness
# and zkVM to <out>: the cycles, each phase's cycles and the output's first word, the parent root, or
# for a run that fails, `failed`, the reason its host or the memory cap gave and, under the cap, its
# peak memory.
#   execute.sh <target dir> <witness dir> <out.jsonl> [pattern]
# <target dir> holds the guests (`build-guests.sh`) and the hosts' release builds under host-sp1/ and
# host-risc0/. `pattern` limits the witnesses to those whose file name matches it (a shell glob), and
# ZKVMS the guests (default "sp1 risc0"; `sp1-keccak` is the SP1 guest on SP1's keccak precompile).
# <out> must not exist, so a re-run never adds to a recorded file; APPEND=1 adds to it, for several
# runs into one file. CAP_MIB=<n> runs each execution under `capped.sh` at that cap.
set -eu
study="$(cd "$(dirname "$0")/.." && pwd)"
target="$1"
witnesses="$2"
out="$3"
pattern="${4:-*}"
if [ -e "$out" ] && [ -z "${APPEND:-}" ]; then
  echo "execute.sh: $out exists; write to a fresh file, or set APPEND=1 to add to it" >&2
  exit 1
fi
errors="$(mktemp)"
trap 'rm -f "$errors"' EXIT
run() {
  if [ -n "${CAP_MIB:-}" ]; then "$study/scripts/capped.sh" "$CAP_MIB" "$@"; else "$@"; fi
}
for witness in "$witnesses"/$pattern.bin; do
  [ -e "$witness" ] || continue
  for zkvm in ${ZKVMS:-sp1 risc0}; do
    case "$zkvm" in
      risc0) host=risc0; elf="$target/risc0/riscv32im-risc0-zkvm-elf/release/zkreplay-guest-risc0" ;;
      *) host=sp1; elf="$target/$zkvm/riscv64im-succinct-zkvm-elf/release/zkreplay-guest-$zkvm" ;;
    esac
    name="$(basename "$witnesses")/$(basename "$witness")"
    # Run from the witness root, so the record names the witness as <book>/<file> and no local path.
    if line="$(cd "$(dirname "$witnesses")" && export RUST_LOG=error && run \
      "$target/host-$host/release/zkreplay-host-$host" execute "$elf" "$name" 2>"$errors")"; then
      echo "$line" | sed "s/\"zkvm\":\"$host\"/\"zkvm\":\"$zkvm\"/" >> "$out"
    else
      reason="$(grep -v '^peak_footprint_mib=' "$errors" | grep -v '^\s*$' | tail -n 2 | tr '\n' ' ' \
        | python3 -I -c 'import json, sys; print(json.dumps(sys.stdin.read().strip()))')"
      peak="$(sed -n 's/^peak_footprint_mib=//p' "$errors")"
      printf '{"zkvm":"%s","witness":"%s","failed":true,"reason":%s%s}\n' "$zkvm" "$name" "$reason" \
        "${peak:+,\"peak_footprint_mib\":$peak}" >> "$out"
    fi
  done
done

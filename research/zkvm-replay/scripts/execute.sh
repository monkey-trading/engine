#!/bin/sh
# Executes each witness in a directory in the executor of each zkVM, and appends one JSON line for each
# witness and zkVM to <out>.
#   execute.sh <target dir> <witness dir> <out.jsonl> [pattern]
# A run that succeeds writes the line that its host program prints. That line holds the cycles, the cycles of
# each phase and the first 32 bytes of the guest's output, which are the root before the command. A run that
# fails writes a line with `failed` set to true, and with the reason. The reason is the last two non-empty
# lines that the host or the memory cap printed to stderr. Under the cap, the line also holds the peak memory.
# The script rewrites the `zkvm` field of each successful line to the guest's name, so that a line from the
# `sp1-keccak` guest says `sp1-keccak`. `cycles.py`, `summary.py` and `mass.py` rely on that name.
# <target dir> holds the guests, which `build-guests.sh` builds, and the release builds of the hosts under
# host-sp1/ and host-risc0/. The pattern is a shell glob that a witness's file name, without `.bin`, must
# match. The environment variable ZKVMS lists the guests to run and defaults to "sp1 risc0". The guest
# `sp1-keccak` is the SP1 guest that uses SP1's keccak precompile.
# The script stops when <out> exists, so that a re-run never adds to a recorded file. APPEND=1 adds to an
# existing file instead, for several runs into one file. CAP_MIB=<n> runs each execution under `capped.sh`
# with that cap in MiB.
# The script does not build the guests or the hosts. `build-guests.sh` builds the guests. The script executes
# the guests and proves nothing. `measure.py` measures proofs.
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
    # Run from the parent of the witness directory, so the record names the witness as <book>/<file> and
    # holds no local path.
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

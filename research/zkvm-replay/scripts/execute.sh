#!/bin/sh
# Executes every witness in a directory in each zkVM's executor and appends one JSON line per witness
# and zkVM to <out>: the cycles, each phase's cycles and the output's first word, the parent root.
#   execute.sh <target dir> <witness dir> <out.jsonl> [pattern]
# <target dir> holds the guests (`build-guests.sh`) and the hosts' release builds under host-sp1/ and
# host-risc0/. `pattern` limits the witnesses to those whose file name matches it (a shell glob), and
# ZKVMS the guests (default "sp1 risc0"; `sp1-keccak` is the SP1 guest on SP1's keccak precompile).
set -eu
target="$1"
witnesses="$2"
out="$3"
pattern="${4:-*}"
for witness in "$witnesses"/$pattern.bin; do
  [ -e "$witness" ] || continue
  for zkvm in ${ZKVMS:-sp1 risc0}; do
    case "$zkvm" in
      risc0) host=risc0; elf="$target/risc0/riscv32im-risc0-zkvm-elf/release/zkreplay-guest-risc0" ;;
      *) host=sp1; elf="$target/$zkvm/riscv64im-succinct-zkvm-elf/release/zkreplay-guest-$zkvm" ;;
    esac
    # Run from the witness root, so the record names the witness as <book>/<file> and no local path.
    if line="$(cd "$(dirname "$witnesses")" && RUST_LOG=error "$target/host-$host/release/zkreplay-host-$host" execute "$elf" \
      "$(basename "$witnesses")/$(basename "$witness")" 2>/dev/null)"; then
      echo "$line" | sed "s/\"zkvm\":\"$host\"/\"zkvm\":\"$zkvm\"/" >> "$out"
    else
      printf '{"zkvm":"%s","witness":"%s/%s","failed":true}\n' "$zkvm" "$(basename "$witnesses")" "$(basename "$witness")" >> "$out"
    fi
  done
done

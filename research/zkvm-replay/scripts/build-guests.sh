#!/bin/sh
# Builds the SP1 and RISC Zero guests with each zkVM's pinned toolchain, as `sp1-build` 6.10.0 and
# `risc0-build` 3.2.0 build a guest: the same target, linker addresses and flags, without rustup.
#   build-guests.sh <toolchains dir, holding sp1/ and r0/> <target dir> [sp1|sp1-keccak|sp1-loop|risc0|risc0-loop]
# Each ELF lands at <target dir>/<guest>/<target triple>/release/zkreplay-guest-<guest>. `sp1-keccak` is
# the SP1 guest with SP1's sha3 patch, which runs keccak on its precompile; `sp1-loop` and `risc0-loop`
# small guests whose cycle count their input sets.
set -eu
study="$(cd "$(dirname "$0")/.." && pwd)"
toolchains="$1"
target="$2"
only="${3:-}"
"$study/scripts/prepare-core.sh"

# The flags each SDK sets, joined by the unit separator as CARGO_ENCODED_RUSTFLAGS takes them.
join() { first=1; for arg in "$@"; do [ $first = 1 ] || printf '\037'; printf '%s' "$arg"; first=0; done; }

for guest in sp1 sp1-keccak sp1-loop; do
  [ -z "$only" ] || [ "$only" = "$guest" ] || continue
  # sp1_primitives::consts::STACK_TOP is 0x7800_0000.
  flags="$(join -C passes=lower-atomic -C link-arg=--image-base=2013265920 -C panic=abort \
    --cfg 'getrandom_backend="custom"' -C llvm-args=-misched-prera-direction=bottomup \
    -C llvm-args=-misched-postra-direction=bottomup)"
  (cd "$study/guests/$guest" && RUSTC="$toolchains/sp1/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_ENCODED_RUSTFLAGS="$flags" \
    CARGO_TARGET_DIR="$target/$guest" cargo build --release --locked --target riscv64im-succinct-zkvm-elf)
done

for guest in risc0 risc0-loop; do
  [ -z "$only" ] || [ "$only" = "$guest" ] || continue
  # risc0_zkvm_platform::memory::TEXT_START is 0x0020_0800.
  flags="$(join -C passes=lower-atomic -C link-arg=-Ttext=0x00200800 -C link-arg=--fatal-warnings -C panic=abort \
    --cfg 'getrandom_backend="custom"')"
  (cd "$study/guests/$guest" && RUSTC="$toolchains/r0/bin/rustc" CARGO_ENCODED_RUSTFLAGS="$flags" \
    CFLAGS_riscv32im_risc0_zkvm_elf="-march=rv32im -nostdlib" CARGO_TARGET_DIR="$target/$guest" \
    "$toolchains/r0/bin/cargo" build --release --locked --target riscv32im-risc0-zkvm-elf)
done

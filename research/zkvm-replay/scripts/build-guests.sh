#!/bin/sh
# Builds the SP1 and RISC Zero guests with the pinned toolchain of each zkVM, without rustup.
#   build-guests.sh <toolchains dir, holding sp1/ and r0/> <target dir> [sp1|sp1-keccak|sp1-loop|risc0|risc0-loop]
# The script uses the same target, linker addresses and flags as `sp1-build` 6.10.0 and `risc0-build` 3.2.0
# use to build a guest. It first runs `prepare-core.sh`. The optional third argument builds one guest only.
# Each ELF is written to <target dir>/<guest>/<target triple>/release/zkreplay-guest-<guest>.
# The guest `sp1-keccak` is the SP1 guest with SP1's sha3 patch, which runs keccak on SP1's precompile.
# The guests `sp1-loop` and `risc0-loop` are small guests, and the input of each sets its cycle count.
# The script does not download the toolchains. `fetch-toolchains.sh` does.
set -eu
study="$(cd "$(dirname "$0")/.." && pwd)"
toolchains="$1"
target="$2"
only="${3:-}"
"$study/scripts/prepare-core.sh"

# Joins its arguments with the unit separator, which is the separator that CARGO_ENCODED_RUSTFLAGS uses. The
# flags are the ones that each SDK sets.
join() { first=1; for arg in "$@"; do [ $first = 1 ] || printf '\037'; printf '%s' "$arg"; first=0; done; }

for guest in sp1 sp1-keccak sp1-loop; do
  [ -z "$only" ] || [ "$only" = "$guest" ] || continue
  # The image base 2013265920 is 0x7800_0000, the value of `sp1_primitives::consts::STACK_TOP`.
  flags="$(join -C passes=lower-atomic -C link-arg=--image-base=2013265920 -C panic=abort \
    --cfg 'getrandom_backend="custom"' -C llvm-args=-misched-prera-direction=bottomup \
    -C llvm-args=-misched-postra-direction=bottomup)"
  (cd "$study/guests/$guest" && RUSTC="$toolchains/sp1/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_ENCODED_RUSTFLAGS="$flags" \
    CARGO_TARGET_DIR="$target/$guest" cargo build --release --locked --target riscv64im-succinct-zkvm-elf)
done

for guest in risc0 risc0-loop; do
  [ -z "$only" ] || [ "$only" = "$guest" ] || continue
  # The text start 0x00200800 is the value of `risc0_zkvm_platform::memory::TEXT_START`.
  flags="$(join -C passes=lower-atomic -C link-arg=-Ttext=0x00200800 -C link-arg=--fatal-warnings -C panic=abort \
    --cfg 'getrandom_backend="custom"')"
  (cd "$study/guests/$guest" && RUSTC="$toolchains/r0/bin/rustc" CARGO_ENCODED_RUSTFLAGS="$flags" \
    CFLAGS_riscv32im_risc0_zkvm_elf="-march=rv32im -nostdlib" CARGO_TARGET_DIR="$target/$guest" \
    "$toolchains/r0/bin/cargo" build --release --locked --target riscv32im-risc0-zkvm-elf)
done

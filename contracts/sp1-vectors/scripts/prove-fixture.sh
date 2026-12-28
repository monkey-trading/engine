#!/usr/bin/env bash
# Makes a fixture proof: SP1 6.10 proves the fixture guest compressed on the statement beside this script, on a
# CPU, and SP1 verifies it. Run it from a scratch directory holding a copy of `contracts/sp1-vectors` and
# `statement.hex` (`contracts/test/fixtures/sp1/statement.hex`), on a host with 32 GB of memory to spare: the
# prover held 15 GB on the fixture. It needs rustup with Rust 1.99.1, curl, Python 3, which unpacks protoc's archive, and GNU time.
# The proof, the program's verifying key and its program hash go to `out/`; copy them to
# `contracts/sp1-vectors/fixtures/compressed/`.
set -euo pipefail
scratch="$(cd "$(dirname "$0")" && pwd)"
cd "$scratch"
export PATH="$HOME/.cargo/bin:$PATH"
digest() { sha256sum "$1" | cut -d' ' -f1; }

# SP1's toolchain for guests, succinct-1.96.0-64bit-v3 for Linux x86_64, pinned by SHA-256.
tag=succinct-1.96.0-64bit-v3
tc_sha=23905647c8ba007bed72e9207ceada06d08023f4dca73c87a122acbe7468ce07
mkdir -p toolchain
if [[ ! -x toolchain/bin/rustc ]]; then
  curl -fsSL --retry 5 -o toolchain.tar.gz "https://github.com/succinctlabs/rust/releases/download/$tag/rust-toolchain-x86_64-unknown-linux-gnu.tar.gz"
  [[ "$(digest toolchain.tar.gz)" == "$tc_sha" ]] || { echo "toolchain SHA-256 mismatch"; exit 1; }
  tar -xzf toolchain.tar.gz -C toolchain && rm toolchain.tar.gz
fi
# protoc v36.2 for Linux x86_64, pinned by SHA-256, which the build of SP1's prover runs.
protoc_sha=121f6c7afe1d4d0e3ea6aab9432038599250134cbf4474cb1167d2c7decd4278
mkdir -p protoc
if [[ ! -x protoc/bin/protoc ]]; then
  curl -fsSL --retry 5 -o protoc.zip "https://github.com/protocolbuffers/protobuf/releases/download/v36.2/protoc-36.2-linux-x86_64.zip"
  [[ "$(digest protoc.zip)" == "$protoc_sha" ]] || { echo "protoc SHA-256 mismatch"; exit 1; }
  python3 -c "import zipfile; zipfile.ZipFile('protoc.zip').extractall('protoc')" && chmod +x protoc/bin/protoc && rm protoc.zip
fi

# The guest, with the flags sp1-build sets.
sep=$'\x1f'
flags="-C${sep}passes=lower-atomic${sep}-C${sep}link-arg=--image-base=2013265920${sep}-C${sep}panic=abort"
flags+="${sep}--cfg${sep}getrandom_backend=\"custom\""
flags+="${sep}-C${sep}llvm-args=-misched-prera-direction=bottomup${sep}-C${sep}llvm-args=-misched-postra-direction=bottomup"
RUSTC="$scratch/toolchain/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_ENCODED_RUSTFLAGS="$flags" \
  nice -n 10 cargo +1.99.1 build --manifest-path sp1-vectors/fixture-guest/Cargo.toml --release --locked \
  --target riscv64im-succinct-zkvm-elf --target-dir target-guest
elf=target-guest/riscv64im-succinct-zkvm-elf/release/sp1-fixture-guest
echo "guest ELF SHA-256 $(digest "$elf")"

# The prover, then the proof.
PROTOC="$scratch/protoc/bin/protoc" nice -n 10 cargo +1.99.1 build --manifest-path sp1-vectors/Cargo.toml --release \
  --locked --features prove --target-dir target-host
python3 -c "import sys; open('statement.bin','wb').write(bytes.fromhex(open('statement.hex').read().strip()))"
export SP1_WORKER_NUM_CORE_WORKERS=1 SP1_WORKER_CORE_BUFFER_SIZE=1 SP1_WORKER_NUM_SPLICING_WORKERS=1 \
  SP1_WORKER_SPLICING_BUFFER_SIZE=1 SP1_WORKER_NUM_RECURSION_PROVER_WORKERS=1 SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE=1
/usr/bin/time -v nice -n 10 target-host/release/sp1-verifier-vectors prove "$elf" statement.bin out 2> prove-time.txt
grep -E "Maximum resident|Elapsed|User time" prove-time.txt
cp "$elf" out/guest.elf
ls -la out

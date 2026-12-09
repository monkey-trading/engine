# Proving engine-core's commands in a zkVM on CPUs

This study measures whether one command of `engine-core` can be proven in a RISC-V zkVM on CPUs
alone, fast enough to settle a replay dispute, and what the chain would pay to verify the proof
without a pairing wrapper. Its measurements are in progress.

## Method

### The step a proof covers

A replay dispute ends at one command. The proof of that step shows that `engine-core`, applied to
the state the agreed root commits, takes the command to the disputed post-state root. The study's
guest is that step (`step/`):

1. It reads a witness: the parent root, the command's bytes, the engine's JSON encoding of the
   entries the command may read, and a part of the state tree holding the paths to every leaf of
   those entries and to every leaf the command writes, with the hash of each subtree off them
   (`step/src/trie.rs`).
2. It checks that the part's root is the parent root.
3. It decodes the engine, re-encodes every leaf of the entries given, as the engine's own root
   computation encodes them, and checks each against the part.
4. It rebuilds the derived indexes, as a trading server starting from a snapshot does
   (`Engine::rebuild_resting`, `Engine::restore_indexes`).
5. It applies the command with `Engine::apply`.
6. It writes every leaf the command changed into the part and takes its root, the post-state root.
7. It makes public the parent root, the post-state root, the hash of the command's bytes, and the
   hash of the events the command emitted.

The guest is `engine-core` built from this repository's source for each zkVM's RISC-V target. One
patch, `patches/engine-core-witness.patch`, exposes the leaf writes a root takes as keys and value
hashes, which engine-core keeps private to the crate. The patch changes no transition and no root.
`scripts/prepare-core.sh` copies the source and applies the patch under `build/`.

### Three witnesses for each command

Each command is captured from a book of the launch book's shape (`crates/core/tests/common/launch_book`)
just before it applies, with the roots before and after it. The witness builder (`src/main.rs`)
builds three witnesses from each capture and runs each through the step natively. A witness that
gives the captured post-state root reproduces the transition.

- **Pruned:** the remaining state, every market, every pending and held deposit, every pending
  markout, and the accounts the command changed or names.
- **Holders:** the pruned witness with every account holding a position, an order or a binary
  contract in the market the command prices, or in every market for a tick.
- **Full:** the whole state.

### Cycles and proofs

The guests run in each zkVM's executor (`hosts/`, `scripts/execute.sh`), which reports the cycles
of each phase of the step. Proofs run on the CPU only. A watchdog (`scripts/capped.sh`) stops any
proof whose resident memory passes 16 GB.

### Verification gas

No zkVM studied ships a verifier that checks its STARK on the EVM without a pairing wrapper. The
gas of a direct verifier is built up from parts. The proof's size is measured, and so is the gas of
each operation such a verifier repeats (`gas/test/Parts.t.sol`). The number of repetitions follows
from the proof system's parameters.

## Re-running

You need macOS or Linux on arm64 or x86_64, a Rust toolchain, Python 3, and Foundry for the gas
parts. The guest toolchains and `protoc` download at pinned tags, each checked against its SHA-256:

```shell
research/zkvm-replay/scripts/fetch-toolchains.sh <toolchains dir>
research/zkvm-replay/scripts/build-guests.sh <toolchains dir> <target dir>
```

Build the hosts in release, SP1's with `PROTOC=<toolchains dir>/protoc/bin/protoc`. On a Mac
without Xcode's Metal compiler, build RISC Zero's with `PATH=research/zkvm-replay/scripts/no-metal:$PATH`.
That stand-in compiles empty Metal kernels, which RISC Zero 3.1.0 never loads, since it proves on
the CPU on macOS.

```shell
cd research/zkvm-replay/hosts/sp1 && CARGO_TARGET_DIR=<target dir>/host-sp1 cargo build --release --locked
cd research/zkvm-replay/hosts/risc0 && CARGO_TARGET_DIR=<target dir>/host-risc0 cargo build --release --locked
```

Capture the commands, build the witnesses, and execute them:

```shell
cd research/zkvm-replay
ZKREPLAY_ACCOUNTS=1000 CAPTURE_DIR=<captures>/a1k cargo test --test commands -- --ignored --nocapture
MASS_ACCOUNTS=1000 CAPTURE_DIR=<captures>/m1k cargo test --test mass_events -- --ignored --nocapture \
  --test-threads=1 --skip mass_rekey mass_
cargo run --bin zkreplay-witness -- <captures>/a1k <witnesses>/a1k
scripts/execute.sh <target dir> <witnesses>/a1k <results>/exec-a1k.jsonl
python -I analysis/cycles.py <witnesses> <results>/exec-*.jsonl > results/cycles.csv
```

Prove one witness, under the memory cap:

```shell
scripts/capped.sh 16000 <target dir>/host-sp1/release/zkreplay-host-sp1 prove \
  <target dir>/sp1/riscv64im-succinct-zkvm-elf/release/zkreplay-guest-sp1 <witness> compressed <proof>
```

Measure the gas parts with `forge test -vv` in `gas/`.

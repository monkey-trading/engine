<!-- prose-check -->
# guest

The replay dispute's step as an SP1 program, built from each release's own source, and the tool that runs it on the
CPU.

A dispute over a checkpoint narrows a disagreement down to one micro-step of one command. A micro-step is one bounded
unit of a command's work, such as one account or one position. The trading server's engine runs each command as a
sequence of these units. The dispute's final step is a zero-knowledge proof that one unit takes the agreed state to the
claimed one. The proof is made by SP1 6.10, a zero-knowledge virtual machine, on CPUs.

The program, `engine-guest`, reads the unit's input and runs the unit with `engine-core`, the same code the trading
server runs. It then commits a statement, which names the vault, the dispute game, the release the checkpoint binds and
the unit's index, and the state before and after the unit. A release records its guest's program hash, so a proof is
always of the release's own code. Each checkpoint names the release it was made under, and the game selects the guest
by that release. A checkpoint made before an upgrade therefore proves under the earlier release's guest.

The guest refuses, and so proves nothing, when the state or the command names a protocol version newer than its own
code knows. It also refuses a state under protocol versions up to V115, whose state root does not commit what a unit
reads.

## Usage

The guest builds for SP1's `riscv64im-succinct-zkvm-elf` target with SP1's Rust toolchain. The build script downloads
the toolchain once at a pinned tag and checks it against its SHA-256. It is pinned for Linux on x86_64 and macOS on
Apple silicon. The script also needs rustup with the image's pinned Rust release, which `scripts/pinned-rust.sh`
prints.

```shell
rustup toolchain install "$(scripts/pinned-rust.sh)" --profile minimal
scripts/build-guest.sh out/guest
scripts/build-guest-host.sh target/guest-host
```

The host tool's build compiles SP1's protobuf definitions with `protoc`. `scripts/build-guest-host.sh` downloads
`protoc` once at a pinned release and checks it against its SHA-256.

The host tool, `engine-guest`, prints the program hash and runs the guest:

| Command | What it does |
| --- | --- |
| `engine-guest program <elf>` | Prints the program hash that a release records for the guest. |
| `engine-guest execute <elf> <input>...` | Runs the guest on each input without proving, and prints its cycles and statement. |
| `engine-guest prove <elf> <input> <proof>` | Proves the unit with a compressed proof, verifies it and saves it. |
| `engine-guest verify <elf> <proof> --program <hash>` | Verifies a proof under the guest that a release records. |

The program hash is the digest of the guest's verifying key, as eight 32-bit words in big-endian order. `execute` holds
each input to the statement saved beside it as `<input>.statement`, where there is one. `verify` takes `--release` to
hold the statement to the release that the checkpoint binds, and `--statement` to hold it to a statement computed
natively.

The trading server's `engine guest-inputs` command writes the inputs from a published log:

```shell
engine guest-inputs --log <log directory> --each-kind --out inputs
engine guest-inputs --log <log directory> --at 120:3 --at 121:0 --out inputs
```

The first command writes the first unit of each kind of work. The second writes the units it names, each as a sequence
number and a unit index within that command. Each input goes to `inputs/<seq>-<unit>-<kind>.input`, beside the
statement that its proof must make.

**A compressed proof needs about 28 GiB of memory** with one prover worker of each kind. SP1's prover reads its worker
settings from the environment, in variables that start with `SP1_WORKER_`. Proving on a smaller machine fails partway
through, so run `execute` there instead.

## Layout

| Path | What it holds |
| --- | --- |
| `program/` | The SP1 program, a thin entry point over `engine_core::guest`, with SP1's patches of `sha3` that run keccak-256 on SP1's precompile. |
| `host/` | The `engine-guest` tool, over SP1's SDK. |

Each is a workspace of its own, with its own lockfile, so the trading server's build never takes SP1's SDK. The
program's lockfile takes every dependency of `engine-core` at the version the workspace's lockfile names, apart from
SP1's patches. `scripts/check-guest-deps.sh` holds it to that.

## Testing

```shell
cargo test -p engine-core --lib guest
cargo test -p engine-core --test guest
scripts/check-guest-deps.sh
scripts/dev-guest.sh
```

The first two run the step natively, on every unit of every reference log of protocol version V116 and later. Each
unit's statement must reach the state that running the whole log reaches. `scripts/dev-guest.sh` builds the guest, runs a dev
trading server, and runs the guest on each kind of unit of its log. It then proves three of the units and verifies each
proof. With `GUEST_PROVE=0` it runs every unit but proves none.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

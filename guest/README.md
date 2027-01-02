<!-- prose-check -->
# guest

The replay dispute's step as an SP1 program, built from each release's own source, the tool that
runs and proves it, and the image that a watcher proves it with. A watcher is anyone who replays the
trading server's public log and checks the checkpoints that the server posts on chain.

A dispute over a checkpoint narrows a disagreement down to one micro-step of one command. A
micro-step is one bounded unit of a command's work, such as one account or one position. The trading
server's engine runs each command as a sequence of these units. The dispute's final step is a
zero-knowledge proof that one unit takes the agreed state to the claimed one. The proof is made by
SP1 6.10, a zero-knowledge virtual machine, on CPUs or on NVIDIA GPUs.

The program, `engine-guest`, reads the unit's input and runs the unit with `engine-core`, the same
code the trading server runs. It then commits a statement, which names the vault, the dispute game,
the release the checkpoint names and the unit's index, and the state before and after the unit.

A release records its guest's program hash, so a proof is always of the release's own code. Each
checkpoint names the release it was made under, and the game selects the guest by that release. A
checkpoint made before an upgrade therefore proves under the earlier release's guest.

The guest refuses, and so proves nothing, when the state names a protocol version newer than its own
code knows. It also refuses a state under protocol versions up to V115, whose state root does not
commit what a unit reads. The guest states a command that names such a version malformed, as it does a command that
does not decode. A proof of that statement is a loss for the checkpoint's signer.

## Usage

The guest builds for SP1's `riscv64im-succinct-zkvm-elf` target with SP1's Rust toolchain. The build
script downloads the toolchain once at a pinned tag and checks it against its SHA-256. It is pinned
for Linux on x86_64 and macOS on Apple silicon. The script also needs rustup with the image's pinned
Rust release, which `scripts/pinned-rust.sh` prints.

A release's program is built on Linux on x86_64. A build on macOS on Apple silicon runs the guest, but
it gives another program hash, and `scripts/build-guest.sh` says so when it runs there.

```shell
rustup toolchain install "$(scripts/pinned-rust.sh)" --profile minimal
scripts/build-guest.sh out/guest
scripts/build-guest-host.sh target/guest-host
```

A commit builds to the same bytes from any checkout path. The script reads the checkout through a
link at `/tmp/engine-guest-checkout`, because Cargo puts the path of `engine-core`, which sits
outside the guest's workspace, into the program's symbol names. Run one guest build at a time on a
machine.

The host tool's build compiles SP1's protobuf definitions with `protoc`.
`scripts/build-guest-host.sh` downloads `protoc` once at a pinned release and checks it against its
SHA-256.

The host tool, `engine-guest`, prints the program hash and runs the guest:

| Command | What it does |
| --- | --- |
| `engine-guest program <elf>` | Prints the program hash that a release records for the guest. |
| `engine-guest execute <elf> <input>...` | Runs the guest on each input without proving, and prints its cycles and statement. |
| `engine-guest prove <elf> <input> <proof> --program <hash>` | Proves the unit with a compressed proof, verifies it and saves it with its statement. |
| `engine-guest verify <elf> <proof> --program <hash>` | Verifies a proof under the guest that a release records. |
| `engine-guest parts <proof> <out>` | Cuts a compressed proof into the parts that the on-chain verifier's transactions carry, and writes them into the directory `out`. |

The program hash is SP1's hash of the guest's verifying key, in the form that SP1's verifiers take a
program's key. `execute` checks that each input's statement matches the one saved beside it as
`<input>.statement`, where there is one. `verify` takes `--release` to check that the statement
names the release that the checkpoint names, and `--statement` to check that it matches a statement
computed natively.

The operator registry's `ReleasePrograms` contract records the program hash of each release's
guest. `prove` accepts that hash as `--program`, for the release that the input specifies. Before
any prover starts, `prove` rejects a guest whose program hash differs. With `--release`, it also
rejects an input that specifies a release other than the checkpoint's.

`prove` proves on SP1's CPU prover, or with `--gpu` on SP1's GPU prover. It writes the statement's
bytes beside the proof, as `<proof>.statement`.

`parts` writes the directory in the layout of the verifier's fixture proof, in
`contracts/test/fixtures/sp1/proof/`. Each part is a file, and `meta.json` holds the statement, the
number of GKR parts and each query group's positions. The cut is the one that `contracts/sp1-vectors`
makes of the fixture, and the tool's tests hold it to the committed fixture byte for byte. A side of
a replay dispute proves with `prove`, then feeds the parts that `parts` writes to the verifier.

The trading server's `engine guest-inputs` command writes the inputs from a published log:

```shell
engine guest-inputs --log <log directory> --each-kind --out kinds
engine guest-inputs --log <log directory> --at 120:3 --at 121:0 --out named
```

The first command writes the first unit of each kind of work. The second writes the units it names,
each as a sequence number and a unit index within that command. A unit index past the command's end
names a step that changes nothing. Each input goes to `<seq>-<unit>-<kind>.input` in the directory
that `--out` names, beside the statement that its proof must make.

**A compressed proof needs about 28 GiB of memory** with one prover worker of each kind. SP1's
prover reads its worker settings from the environment, in variables that start with `SP1_WORKER_`.
Proving on a smaller machine fails partway through, so run `execute` there instead.

### The prover image

The prover image holds four parts: the release's guest program, the `engine-guest` host tool,
SP1's GPU prover and the CUDA runtime that the GPU prover loads. Its entry point is
`engine-guest prove` on the guest program, so a watcher can prove a step on the CPU with Docker
alone. The GPU prover also needs NVIDIA's driver and its Container Toolkit.

Each release publishes the image as an OCI archive, and the release manifest records the image's
digest. [Proving a replay dispute's step](../docs/proving.md) shows how to check the image and run
it.

`scripts/build-prover-image.sh` builds the image from a commit and the guest's ELF, for Linux on
x86_64. It needs Docker with buildx, and it writes `engine-prover.tar` and the image's digest,
`engine-prover.digest`:

```shell
scripts/build-prover-image.sh out/guest/engine-guest out/prover
```

The same commit and guest build to the same digest on any machine. The script builds in a BuildKit
builder of its own, at a pinned version, and removes the builder when it exits.

`scripts/check-prover-image.sh` runs a built image on step inputs, and CI's guest job runs it. It
checks the guest's program hash, runs each input in SP1's executor to its native statement, and
checks both rejections before proving.

With `PROVER_IMAGE_PROVE=<input>`, the script also proves that input in the image and verifies the
proof. One such proof ran on the CPU of the SEV-SNP test host. It covered a 12.2 million-cycle step
from the budget tests below, and it peaked at 37.4 GiB of memory. That is the container's peak, as
its cgroup reports it in `memory.peak`. The 28 GiB above is the summed resident memory of the
prover's processes, as the zkVM study measured it on larger steps.

Without `PROVER_IMAGE_PROVE`, the check proves nothing and needs a few GiB:

```shell
scripts/check-prover-image.sh out/guest out/guest-inputs
```

## Layout

| Path | What it holds |
| --- | --- |
| `program/` | The SP1 program, a thin entry point over `engine_core::guest`, with SP1's patches of `sha3` that run keccak-256 on SP1's precompile. |
| `host/` | The `engine-guest` tool, over SP1's SDK. |
| `image/` | The prover image's Dockerfile. |
| `deny.toml` | The supply-chain policy that `cargo deny` checks both workspaces against. It is the workspace's own, with the changes that SP1's code needs, each with its reason. |

The program and the host are each a workspace of its own, with its own lockfile, so the trading
server's build never takes SP1's SDK. The program's lockfile takes every dependency of
`engine-core` at the version the workspace's lockfile names, apart from SP1's patches.
`scripts/check-guest-deps.sh` holds it to that.

## Testing

```shell
cargo test -p engine-core --lib guest
cargo test -p engine-core --test guest
PROTOC="$PWD/target/guest-protoc/bin/protoc" cargo test --manifest-path guest/host/Cargo.toml --release
scripts/check-guest-deps.sh
scripts/dev-guest.sh
```

The first runs the step's own tests natively. The second runs every unit of every reference log of
protocol version V116 and later natively, and each unit's statement must reach the state that
running the whole log reaches. The third runs the host tool's own tests, after
`scripts/build-guest-host.sh` has fetched `protoc`.

`scripts/dev-guest.sh` builds the guest, runs a dev trading server, and runs the guest on each kind
of unit of its log. It then proves three units that the trading server names and verifies each
proof. With `GUEST_PROVE=0` it runs the first unit of each kind and proves none. `GUEST_PROOF_DIR`
names a directory that keeps the proofs, each beside its input and statement, with the guest and its
program hash.

## Measuring the per-step budget

A step's proof must fit in the dispute's time and the prover's memory. A dispute allows 6 hours for
the proof, and the SEV-SNP host proves 12,000 to 16,000 SP1 cycles a second. The guest therefore has
a budget of 250 million cycles for any one unit of any command, and a design target of half that,
125 million cycles. `scripts/guest-budget.sh` measures how close the most expensive units come to
both.

```shell
scripts/guest-budget.sh out/budget
```

The script is for the SEV-SNP host, which has 24 cores and about 93 GiB of memory. It builds the
guest and the host tool. It then runs engine-core's ignored `guest_budget` tests in release, which
write five groups of inputs under `out/budget/inputs`:

| Group | What its inputs measure |
| --- | --- |
| `fixed/` | The part of a step that every unit pays. A witness always carries each market's entries and the rest of the state, so this input is the first unit of a `Tick` on a state with 256 markets. Each market has every size cap filled, a pending listing notice and quotes from 16 sources. The engine also lists as many binary strikes as it allows. The largest parts of the rest of the state have entries of their own, which a witness gives only to a unit that reads them. Each of those parts is filled to its caps. |
| `scales/` | The same unit with those large parts holding a quarter, a half, all and twice the entries their caps allow. Each entry's own lists stay at their caps. Each input is also written under protocol version `V122`, in which the rest of the state holds those parts. The group also holds units of a `Tick` on the state with those parts at their caps. They are the first unit of each kind of work, and the unit of each kind that reads the most entries. Each restriction in these inputs is a temporary limit that a governance vote sets on one market's margin bands. While any restriction applies to a market, the engine stores the market's baseline. The baseline is the margin bands, house cap and house cap floor that apply to the market without restrictions. The house is the account that takes the other side of every trade. A market's house cap limits the house's net position in that market. The house cap floor is the least the house cap may be. In `units/`, every restriction lapses at the `Tick`, and the lapse writes each baseline back into its market's listing. In `units-one/`, one restriction lapses and the others still apply. The script runs these inputs for their cycles and proves none of them. |
| `scales/units-v126/` and `scales/units-without-notices/` | The same units of a `Tick` as in `units/`. A pending listing notice announces a change to a market's listing that takes effect later. A market's bounds are its pending listing notice and the limits on its listing, such as the spread and margin bands it was first listed with. In `units-v126/`, under protocol version `V126`, each notice is stored in one entry with the market's other bounds. In the latest version, each notice has an entry of its own. `units-without-notices/` holds the units under the latest version, on a state with no pending listing notice. The script runs these inputs for their cycles and proves none of them. |
| `scales/bounds-<command>-<version>/` | The units of three commands that read a market's bounds but not its pending listing notice. Each directory's name ends in its protocol version, the latest or `V126`, in lower case. The `params` command is a parameter notice with a volume tier table, which checks every listed market's spread bands. The `listing` command is a listing notice that replaces a pending one. The `ceiling` command adopts a lower close-spread ceiling for one market. The script runs these inputs for their cycles and proves none of them. |
| `families/` | The same state with two families, each an owner and ten sub-accounts. Every account holds a position in every market and binary bets on every strike. A top-tier account has 250 slots for working orders and take-profit and stop-loss levels together. Each account takes levels on up to half of them and fills the rest with working orders. The unit's two lists name one family each. The guest does not bound the length of a list that a side posts. The dispute game's bound on it sets the largest pair of lists, and the budget needs measuring again at that bound. |
| `active/<case>/` | The units that do more work as an account holds more, on that state before its large parts are filled, for an account of the first family. It holds a position in every open market, long in the even ones and BTC-USD and short in the odd ones, so that each of the 30 offset groups, which together name the 239 equity markets the state lists beside AAPL, holds both sides. The cases are an order, which runs the account's risk check, a price that takes the account below its close-out level, and the daily rollover. Each case writes the first unit of each kind and the unit of each kind that reads the most entries. |
| `kinds/<case>/` | The first unit of each kind of work, and the unit of each kind that reads the most entries. The cases are an order, a crash that closes out accounts, the end of an emission period, the end of a staking epoch and a daily rollover. These run on the launch book, which holds 100,000 accounts on 34 markets. |

The offset groups are named in the parameters before the protocol activates, so that they are the launch grid. The tests print the number of strikes and the accounts that the state reached. A cap that the state
does not reach appears there, for example when the engine lists fewer strikes than its limit of
2,000.

The script then runs the guest on every input in SP1's executor for its cycle count. Proving every
input would take days, so it proves the `fixed` and `families` inputs and the eight units of `active` and
`kinds` together with the most cycles. It proves them one after another under GNU `time`, which measures wall time,
CPU time and peak memory. A proof's time follows its cycles. The worker settings default to one
worker of each kind, as in `scripts/dev-guest.sh`, and the `SP1_WORKER_` variables override them.

| Variable | Effect |
| --- | --- |
| `GUEST_BUDGET_PROVE=0` | Runs each input in the executor and proves none, which needs little memory. |
| `GUEST_BUDGET_PROVE_TOP` | Sets how many of the `kinds` inputs with the most cycles are proved. The default is 8. |
| `GUEST_BUDGET_ACCOUNTS` | Sets the launch book's size. The default is 100,000. |
| `GUEST_BUDGET_SCALE` | Shrinks the fixed part and the families to a per cent of their size, for a check on a small machine. |

The run takes about a day, because each proof takes hours at the speed that the table reports. The
`fixed` and `families` proofs are the longest. Building the 100,000-account book for each case takes
a few minutes and several gigabytes. A compressed proof needs about 28 GiB of memory with the
default settings, and the inputs and the build need a few gigabytes of disk. These figures are
estimates, so the table, not this page, is the measurement.

The script writes one JSON line per input to `out/budget/results.jsonl`, and one per proof to
`out/budget/proofs.jsonl`. It ends by printing a table, with the inputs that cost the most cycles
first:

```text
input                          kind          cycles    prove_wall_s  cpu_s    peak_memory  proof_bytes  cycles_per_s  verdict
fixed/tick.input               fixed         <cycles>  <seconds>     <cpu>    <MiB> MiB    <bytes>      <rate>        within target
kinds/crash/12-3-prices.input  crash:prices  <cycles>  -             -        -            -            -             within budget
```

The verdict is `within target` at or under 125 million cycles, `within budget` at or under 250
million, and `OVER BUDGET` above that. The cycles of `families` less those of `fixed` are what two
families add. The `active` inputs bound the work of a step on the largest state. A `kinds` input carries only
the launch book's 34 markets. It samples the shape of each kind of unit and bounds nothing on the largest state.

### Profiling a unit

The executor can sample which functions a unit's cycles go to. `scripts/guest-profile.py` explains how to build the
host tool with SP1's profiler and run it with `TRACE_FILE` and `TRACE_SAMPLE_RATE`. It then prints the functions with
the most cycles, on their own and with their callees. A rate of 1,000 suits 1.5 billion cycles, and 4,000 suits 6 billion.
`budget/` holds a run's table (`table.txt`), its results and proofs (`results.jsonl` and `proofs.jsonl`) and the
profiles of the `fixed` and `families` inputs. The profiles come from an earlier run than the table.

The table was measured at [`e443bab9d`](https://github.com/monkey-trading/engine/commit/e443bab9d60fdfa6c4f0b866bd8c25aa5b6d4c07),
protocol version `V127`. The run was on 1 and 2 January 2027 on the SEV-SNP host. Later changes to the guest's cycle
costs are not in it.

Of its 482 inputs, 72 are over the budget of 250 million cycles. All of them are on a state that the size caps allow
and the launch book does not reach:

- The `active` inputs are for an account that holds every market. 7 units of an order cost up to 2,125 million cycles,
  6 of a crash up to 2,360 million and 8 of a rollover up to 1,405 million.
- The `scales` inputs are a `Tick` with the remaining state's parts at their caps. The `begin`, `dispatch`, `prices`,
  `stress_markets` and `timeline` units cost up to 708 million cycles. Under `V126`, the `dispatch` unit of the
  `params` command costs 1,685 million.
- The `scales/v122-*` inputs at 50, 100 and 200 per cent of the caps cost 265, 513 and 1,036 million cycles.

The `fixed` input costs 29 million cycles, `families` 100 million, and every `kinds` input at most 36 million.

Four inputs were proved, one at a time on the CPU with one worker of each kind:

| Input | Cycles | Wall time | Peak memory |
| --- | --- | --- | --- |
| `fixed` | 29 million | 18 minutes | 40 GiB |
| The largest `kinds` unit | 36 million | 20 minutes | 41 GiB |
| `families` | 100 million | 42 minutes | 49 GiB |
| The largest unit within the budget | 231 million | 3 hours 7 minutes | 60 GiB |

The `active` inputs are executed and not proved. At the 20,600 cycles a second of the largest proof, a proof of 2,000 million cycles would take about a day.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

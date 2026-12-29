<!-- prose-check -->
# Proving a replay dispute's step

This page shows how a watcher proves one step of a replay dispute on a machine of their own, with
the prover image that each release publishes.

A watcher is anyone who replays the trading server's public log and checks the checkpoints that the
server posts on chain. Each checkpoint carries a state root, a fingerprint of the whole state, which
the trading server signs. [Verifying the trading server](verifying.md) shows how to replay the log.

A replay dispute challenges a checkpoint whose state root the log does not produce. The dispute
narrows the disagreement down to one step, which is one bounded unit of a command's work. It ends
with a zero-knowledge proof of what that step does.

The proof must be made with the guest of the release that the disputed checkpoint records. The guest
is an SP1 program that runs one step with the trading server's own code. SP1 is the zero-knowledge
virtual machine that proves it. [guest/README.md](../guest/README.md) describes the guest.

## What the image holds

| Part | Where | What it does |
| --- | --- | --- |
| `engine-guest` host tool | `/usr/local/bin` | Proves and verifies a step with the guest |
| The release's guest program | `/prover/engine-guest` | Runs the step, as the release manifest records it |
| SP1's GPU prover, `sp1-gpu-server` 6.10.0 | `/prover/.sp1/bin` | Proves on an NVIDIA GPU, for `engine-guest prove --gpu` |
| NVIDIA's CUDA runtime 12.8 | `/usr/lib/x86_64-linux-gnu` | The library that the GPU prover loads |

The image is for Linux on x86_64. Its entry point is `engine-guest prove` on the release's guest
program. A container's arguments are therefore the step's input, the proof's path and the options
of `prove`. The image proves on the CPU, or on an NVIDIA GPU with `--gpu`. The machine that runs the
container supplies the GPU's driver.

No dispute game is deployed yet. A proof made today can be checked with `engine-guest verify`, but
it cannot yet be submitted. In the design, the dispute game verifies every proof on chain. A
machine that proves can therefore delay a proof, but it cannot make a false proof pass.

## Prerequisites

The commands on this page use these tools:

- Docker, which runs the image. Its `buildx` plugin also rebuilds the image. The image was checked
  with Docker 29.8 and buildx 0.37.
- `jq`, which reads the image's archive. The page's commands were checked with jq 1.7.
- `gh`, GitHub's command-line tool, version 2.49 or later, whose `attestation verify` command checks
  the release's files.
- `skopeo`, version 1.6 or later, which has the `--preserve-digests` option and copies the image
  into a registry.
- `cast`, from Foundry, which reads the chain. The page's commands read the output of Foundry 1.8's
  `cast`.
- The `engine` binary, which the [README](../README.md) shows how to build.

## Getting the image

Each release publishes the image as `engine-prover.tar`, an OCI archive, with an attestation. Every
other file of the release has an attestation of the same kind. The release manifest records the
image's digest as `prover_image` in its `[guest]` table. The digest is the SHA-256 of the image's
OCI manifest, and a registry identifies the image by it.

A release's manifest is `release.toml`. A staging pre-release, whose tag ends in `-rc.<N>`,
publishes `release-staging.toml` in its place. Use that file in the commands below for a
pre-release, and its tag in `--source-ref`.

The following commands check the archive's attestation, and print two digests. The first is the
digest of the image in the archive, and the second is the digest that the release manifest records:

```shell
gh attestation verify engine-prover.tar --repo monkey-trading/engine --deny-self-hosted-runners \
  --signer-workflow monkey-trading/engine/.github/workflows/release.yaml \
  --source-ref refs/tags/v<version>
tar -xOf engine-prover.tar index.json | jq -r '.manifests[0].digest'
grep prover_image release.toml
```

`<version>` is the release's number, such as `0.1.0`. **If the two digests differ, do not use the
archive.** [The enclave image's README](../image/README.md#verify-a-release) shows how to check the
release's other files.

A cloud machine runs an image from a registry. `skopeo` copies the archive into a registry of your
own and keeps its digest:

```shell
skopeo copy --preserve-digests oci-archive:engine-prover.tar \
  docker://<registry>/engine-prover:v<version>
```

`<registry>` is your registry's host and path. Refer to the image by its digest afterwards, as
`<registry>/engine-prover@<digest>`, so that a machine runs this image and no other.

Anyone can also rebuild the image from the release's tag. The build runs on Linux on x86_64, and
needs Docker with `buildx`, `jq` and the tools that [guest/README.md](../guest/README.md#usage)
lists:

```shell
git checkout v<version>
scripts/build-guest.sh out/guest
scripts/build-prover-image.sh out/guest/engine-guest out/prover
```

The last command prints the image's digest, which must be the one in the release manifest.

## Proving a step

A proof needs three values besides the published log:

- the deployed dispute game's address, which the proof's statement must contain;
- the release that the chain records with the disputed checkpoint;
- the program hash that the chain records for that release.

The vault's checkpoint store records each checkpoint's release, and the operator registry's
`ReleasePrograms` contract records each release's program hash. The dispute game checks the proof
against that program hash. These commands read both:

```shell
store=$(cast call <vault> 'checkpointStore()(address)' --rpc-url <rpc>)
release=$(cast call "$store" \
  'checkpointAt(uint64)((bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,address,uint64,uint16,uint64,uint64,uint64,uint64))' \
  <checkpoint> --rpc-url <rpc> | tr -d '() ' | cut -d, -f6)
programs=$(cast call <operator registry> 'releasePrograms()(address)' --rpc-url <rpc>)
cast call "$programs" 'programOf(bytes32)(bytes32)' "$release" --rpc-url <rpc>
```

`<vault>` is the vault's address, and `<checkpoint>` is the disputed checkpoint's sequence number.
`<operator registry>` is the address that the release's configuration gives as
`[custody.evm.staking.registry] contract`. `<rpc>` is an RPC endpoint of the vault's chain. The
second command keeps the sixth field of the stored checkpoint, its release. The last command
prints the program hash.

`engine guest-inputs` writes the step's input from the published log, beside the statement that
its proof must make:

```shell
engine guest-inputs --log <log> --at <seq>:<unit> --game <game> --out step
```

`<log>` is the log's directory or URL. `<seq>:<unit>` identifies the step by its command's sequence
number and the step's index in the command. `<game>` is the deployed dispute game's address. While
no dispute game is deployed, leave out `--game`. The statement then names the zero address as its
game, and `engine-guest verify` still checks the proof against that statement.

The input is `step/<seq>-<unit>-<kind>.input`. `<kind>` is the kind of work that the step does.
The input's statement has the same name with `.statement` added.
[The command-line reference](command-line.md) describes the command's other options.

The container proves on a GPU with the following command:

```shell
docker run --rm --gpus all --ipc=host -v "$PWD/step:/work" <registry>/engine-prover@<digest> \
  <name>.input <name>.proof --program <program> --release "$release" --gpu
```

`<name>` is the input's name without `.input`, and `<program>` is the program hash that `cast`
printed. Without a GPU, leave out `--gpus all` and `--gpu`, and the container proves on the CPU.

SP1's CPU prover reads its worker settings from environment variables that start with
`SP1_WORKER_`. The image sets each of the six to 1, which runs one worker of each kind with small
buffers. `docker run -e` sets other values, which prove faster and need more memory.

SP1's executor stores the guest's memory and its trace in shared memory, `/dev/shm`. Docker gives a
container 64 MiB of shared memory by default. `--ipc=host` gives the container the machine's own
shared memory, which Linux sizes at half the machine's memory. A `--shm-size` as large as the
machine's memory also works. **Without either, the executor stops with a bus error before the proof
starts.**

Before it starts proving, the container checks that its guest's program hash is the one given. It
also checks that the input specifies the release that the chain records for the disputed checkpoint.
**If either check fails, the image is the wrong release's, or the input is a step under another
checkpoint, and the container exits without proving.**

Otherwise the container writes the proof to `step/<name>.proof`, and the statement's bytes to
`step/<name>.proof.statement`. It also prints one line of JSON with the setup and proving times and
the statement. The proof's statement must match the one that `engine guest-inputs` computed:

```shell
cmp step/<name>.proof.statement step/<name>.input.statement
```

`cmp` prints nothing when they match.

## Checking a proof

The image also verifies a proof under the program hash, with `engine-guest verify`:

```shell
docker run --rm --ipc=host -v "$PWD/step:/work" --entrypoint engine-guest \
  <registry>/engine-prover@<digest> verify /prover/engine-guest <name>.proof --program <program> \
  --release "$release" --statement <name>.input.statement
```

The command prints the proof's statement as JSON, and fails if the proof does not verify.

## Choosing a machine

A machine that runs the image needs:

- Linux on x86_64 with Docker;
- for the GPU prover, an NVIDIA GPU, a driver of version 570.26 or later, which supports CUDA
  12.8, and the NVIDIA Container Toolkit, which provides `--gpus`;
- for the CPU prover, more memory than the 37.4 GiB that the measurement below reached at the
  image's worker settings, and more with more workers or a larger step.

The replay dispute's design gives the proof 6 hours. On a server with a 24-core AMD EPYC 8224P and
about 93 GiB of memory, the CPU prover proves 12,000 to 16,000 SP1 cycles a second. The guest's
budget for one step is 250 million cycles, which that server proves in about 4 to 6 hours.
[The zkVM study](../research/zkvm-replay/README.md#proving-time-and-memory-on-cpus) describes the
measurement.

On the same server, the image proved one step from the guest's
[budget tests](../guest/README.md#measuring-the-per-step-budget), at the image's own worker
settings. The step was the last step of an order command, and the step's kind is `finish`. The
state held 10,000 accounts, and the step took 12.2 million cycles. Its proving time was 392
seconds, and its setup took 3.6 seconds.

The proving container's memory peaked at 37.4 GiB, as the container's cgroup reports it in
`memory.peak`. A larger step or state may need more memory.

This page does not yet recommend an instance type or give the cost of a proof, because neither has
been measured on cloud machines.

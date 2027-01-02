<!-- prose-check -->
# sp1-verifier-vectors

This Rust tool checks the on-chain verifier of SP1 6.10's compressed proof against SP1's own
verifier.

The verifier, in [`contracts/src/sp1/`](../src/sp1/), checks an SP1 compressed proof directly on
chain, across many transactions. This tool builds against SP1's released verifier crates, pinned at
version 6.10.0 with their checksums in `Cargo.lock`. It writes the parts of the verifier that are
generated from SP1's code, and the fixtures that the contracts' tests replay.

Every value in those files comes from SP1's code, so a test that passes shows that the contract
reached SP1's result on the same input. The tool sits in a Cargo workspace of its own, so the
trading server never builds SP1.

## Usage

Run the commands from this directory. Each takes the `contracts/` directory as its last argument.

```shell
cargo run -- generate ..
cargo run -- vectors ..
cargo run -- parts fixtures/compressed ..
cargo run -- check ..
```

| Command | What it does |
| --- | --- |
| `generate` | It writes the contracts in `src/sp1/generated/`. They are the Poseidon2 permutation with SP1's round constants, the compress machine's shape, its interactions, and its constraints as programs that the contracts interpret. |
| `vectors` | It writes `test/fixtures/sp1/vectors.json`, random test vectors of the field, the hash, the challenger and the multilinear functions, each computed by SP1's code. |
| `parts` | It cuts the fixture proof into the parts that the verifier's transactions carry, and writes each part to a file in `test/fixtures/sp1/proof/`. The directory also holds the altered proofs that SP1 refuses, in `mutations/`, and a griefer's header. Its `meta.json` holds the statement, the program hash, the queries that each transaction checks, and the challenger's state after the GKR proof, the zerocheck and the commitments' check in SP1's own verifier. |
| `check` | It exits with status 0 only when the generated contracts, the test vectors and the proof's files are what this build of SP1's code writes. CI runs it. |
| `inspect fixtures/compressed` | It prints SP1's verdict on the fixture proof and the sizes of its parts. |
| `stats` | It prints the compress machine's chips: their widths, constraints, interactions and programs. |

## Layout

| Module | Contents |
| --- | --- |
| `lib`, `main` | Each command, and the command line that runs it. |
| `poseidon2`, `shape`, `air`, `generate` | The generated contracts. The permutation's linear layers are read from SP1's own layers and checked against the structure that the generated code computes. |
| `vectors` | The primitives' test vectors. |
| `proof`, `parts`, `writer`, `trace`, `mutate` | The fixture proof as SP1 saves it, its parts in the byte layout that `ProofReader.sol` reads, SP1's verifier run piece by piece, and the altered proofs. |
| `prove` | With the `prove` feature only, the fixture proof itself, made with SP1's CPU prover. |
| `fixture-guest/` | The fixture's SP1 program. It commits the 576-byte statement that it reads, as the replay dispute's guest commits its statement. |

## Testing

```shell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- check ..
cargo deny check
```

`cargo test` holds each chip's constraint program to SP1's own evaluation. `cargo deny check`
applies [`deny.toml`](deny.toml), the repository's dependency policy with the exceptions that SP1's
crates need. CI runs these commands, but it does not build the `prove` feature, which compiles SP1's
whole prover; the proving script builds it.

The repository's line-cap check, `scripts/check-file-loc.sh`, allows each Rust file under
`contracts/sp1-vectors/` at most 500 lines that are not comments.

The contracts' own tests replay the fixtures, from `contracts/`:

```shell
forge test --match-path 'test/sp1/*'
```

## The fixture proof

`fixtures/compressed/` holds an SP1 6.10 compressed proof of the fixture guest. The guest committed
`test/fixtures/sp1/statement.hex`, whose fourth word is the release `0x1111…11`. The files are the
proof as the SDK saves it (`proof.bin`), the program's verifying key (`vk.bin`), and its program
hash (`program`).

[`scripts/prove-fixture.sh`](scripts/prove-fixture.sh) made the proof on a server with 24 cores and
93 GB of memory. It took 93 seconds and held a peak of 15 GB. The script builds the guest with SP1's
toolchain, pinned by SHA-256, and builds this tool with the `prove` feature. It then proves the
statement and verifies the proof.

To make the proof again, you need a Linux x86_64 server with at least 32 GB of memory to spare,
rustup with Rust 1.99.1, curl, Python 3 and GNU time.

Copy this directory, the script and
`statement.hex` into an empty directory on the server, and run the script there. The guest's ELF had
the SHA-256 `bb007e0e6f36d99c5596dda53a3514661113c59ae98a1fc9a8369be7634741fe`. A new proof differs
from this one, because SP1's prover grinds its proofs of work, so the fixtures must then be written
again.

## Transactions and gas

The fixture proof verifies in 69 transactions. Seven of them carry the transcript: the header, the
GKR proof in three parts of up to seven layers, the zerocheck, the jagged reduction and the dense
commitment's folding rounds. The other 62 transactions check the 124 queries, two in each, in any
order.

[`snapshots/Sp1StepVerifier.json`](../snapshots/Sp1StepVerifier.json) records the gas of each
transcript transaction and of the most expensive query transaction, and the contracts' tests fail
when a figure changes. No transaction uses more than 23 million gas, below the 32 million that an
Arbitrum transaction may use.

These figures are the fixture's. A proof of a larger trace has wider rows, so each of its queries
and its dense commitment's part cost more. The jagged reduction keeps a trace's padded area at most
2^29, so the widest proof has 512 stacked columns, against the fixture's 86.

`test/sp1/Sp1VerifierWidest.t.sol` adds what the extra columns cost to the fixture's transactions,
and the snapshot records the result. The dense commitment's part then takes about 19 million gas,
the jagged part about 20 million, and a transaction of two queries about 27 million.

A submitter chooses how many GKR layers each part holds and how many queries each transaction
checks, since the contract accepts any number of either.

## Where the verifier departs from SP1's code

The verifier ports `SP1CompressedVerifier::verify_compressed_with_public_values` step by step. It
observes and samples what SP1's verifier observes and samples, in the same order. The tests compare
the challenger's state with SP1's after the GKR proof, after the zerocheck and after the
commitments' check. The verifier departs from SP1's code in the ways below. Each departure either
refuses a proof that SP1 would accept, or reaches SP1's result by another route.

These departures refuse more than SP1 does:

- **The public values' digest.** SP1 accepts a committed digest that is either the SHA-256 or the
  BLAKE3 hash of the public values. The verifier accepts only the SHA-256 hash, which the fixture
  guest commits, as the replay dispute's guest does.
- **The program and the statement.** SP1's verifier takes any program hash and any public values
  from its caller. The verifier opens a session only for a statement of 576 bytes, and only for a
  program hash that the release record names for the statement's release.

These departures reach SP1's result by another route:

- **Where some checks run.** A check that reads no challenge refuses the same proofs wherever it
  runs. The verifier runs each such check in the transaction that reads its values, so only the
  point at which a proof is refused moves:
  - The chips' heights: that each bit is 0 or 1, and that a height with its top bit set has no other
    bit set. SP1 checks them in its zerocheck, and the verifier in the header.
  - The public values. SP1 checks them after the shard proof, and the verifier in the header.
  - The jagged tables' round count and preprocessed widths. SP1 checks them before the GKR proof,
    and the verifier in the jagged part.
  - The compress key's tree path. SP1 checks it after the shard proof, and the verifier in the
    header.
  - The jagged tables' row counts and main widths, against the chips. SP1 checks them after the
    dense commitment's check, and the verifier before the jagged reduction.
  - The final polynomial. SP1 checks it after the queries, and the verifier before the proof of work
    that samples them.
- **The prefix sums' order.** SP1 requires `full_geq` of each pair of consecutive prefix sums, taken
  as bits, to be 1. On bits, `full_geq` is 1 exactly when the second number is at least the first,
  so the verifier compares the numbers.
- **The jagged evaluation's equality polynomials.** SP1 multiplies one factor for each coordinate.
  The verifier builds a table of the factors' products over each group of seven coordinates once,
  then multiplies one entry for each group. The product is the same.
- **The constraints.** SP1 evaluates each chip's constraints through the chip's `eval`. This tool
  records what `eval` computes as a program, with shared subexpressions computed once, and the
  contracts run the programs. The tests hold every program to SP1's own evaluation on random inputs.
- **The arithmetic.** Where the contracts compute a value by another algorithm than SP1's, such as
  an extension element's inverse or the Poseidon2 permutation's linear layers, the tests hold it to
  SP1's value.
- **The queries.** SP1 checks the openings of all 124 queries against each tree together. The
  verifier checks each query on its own, a few in each transaction, in any order, against the same
  trees. It checks each tree's commitment once, before the queries. The queries do not depend on
  each other, so the order does not change the result.
- **The transactions.** SP1 verifies a proof in one call. The verifier splits the transcript into
  parts and carries the state between them in calldata: the challenger, and what later parts read.
  The session stores the keccak-256 of each state that it has reached, and a part may only continue
  from such a state. A part that reads values again, such as the public values or the chips' opened
  values, holds them to a hash that the state carries.
- **The proof's encoding.** The verifier reads a byte layout of its own, which this tool writes from
  the proof as SP1 saves it. The layout holds the values that SP1's verifier reads, in the order it
  reads them, with their counts.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

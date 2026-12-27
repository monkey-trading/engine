<!-- prose-check -->
# engine-core

`engine-core` is the engine. It is the deterministic state machine that holds every account and
market and enforces the trading rules.

The trading server puts each command that it admits in order. The engine applies each command to its
state, and returns the events that the command produced. Commands include orders, venue prices,
deposits, withdrawals, operator instructions and clock ticks. After any command, the engine can
compute the state root, which is a keccak-256 Merkle root over the entire state.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command, and
every amount of money is a fixed-point integer (`Fixed`). Anyone can therefore replay a published
log against the crate, and reproduce every state root that the server signed.

`engine-node` runs the engine inside an enclave, which is a virtual machine whose memory the host
cannot read or change. `engine-node` also uses this crate to replay published logs. At regular
intervals the enclave signs a checkpoint, which commits to the state root, and posts it to the
vault, the contract that holds the collateral. [The trading rules](../../docs/trading-rules.md) set
out the rules that the engine enforces, and define its trading terms.

## Usage

A caller creates an engine, applies each command in order, and reads the state root. The table
after the example gives the other entry points.

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

| Entry point | What it does |
| --- | --- |
| `Engine::account_proof` | It proves an account's balance and positions, and the markets that the account holds, against the last state root. `AccountProof::verify` checks the proof against a signed checkpoint's root, and `src/merkle/mod.rs` documents its layout. |
| `Engine::quote` | It prices an order with the functions that execute it, without changing the state. |
| `Engine::exit_proof` | It builds the proof that an account presents to the vault's exit, which pays each account if checkpoints stop. |
| `Engine::step` | It runs one unit of a command, which is one bounded part of its work, such as closing one position after a price move. Custody, governance and carry commands run in units too, such as one deposit at a time when a batch of deposits becomes final. A unit starts from the state that the root commits to, and from a `Continuation` that holds everything else that a later unit reads. `apply` runs every unit in one call. [`src/machine/`](src/machine/mod.rs) lists the work that takes one unit at a time. |
| `Engine::claim_at` | It gives the state root and the continuation's hash after a unit. A replay dispute, in which two sides disagree about a command, posts this pair as a claim. |
| `Engine::trace_bound` | It gives the most units that a command could take, which decides when `apply` counts them. Every command must fit the dispute's horizon of 2^32 units, and the engine keeps the last 4,096 for the command's end. A command that reaches 2^32 less 4,096 units goes back to a restore point, which saves the state root and the event stream at one place in the command. A catch-up of the rollovers, weekend closures and corporate actions due since the previous command stops at its latest boundary with a restore point, and the next command goes on from there. Any other command goes back to its start, and the engine rejects it. The limit never changes a command's outcome. [`src/machine/horizon/`](src/machine/horizon/mod.rs) gives the full rules. |
| `witness::Witness::step` | It runs one unit from a witness, which is the part of the state that the unit reads with its proof against the claim's root. [`src/witness/`](src/witness/mod.rs) says what a witness holds, and what the step checks and returns. |

The rules are versioned. A log activates each protocol version at a recorded sequence number, so an
old log replays under the rules of its time. [`src/protocol/versions.rs`](src/protocol/versions.rs)
lists every version. An activation walks each collection it changes one record per unit, but for the
few steps that [`src/admin/activation/`](src/admin/activation/mod.rs) runs as one unit each.

Clients sign each request under an EIP-712 domain bound to the chain and the vault, with the
account's next nonce and an expiry at most five minutes ahead. The `sign_request` example signs any
client request as a wallet would. From the repository root, with Cargo and `jq`, this command signs
the signing fixture's first request with the key that `SIGNER_KEY` holds:

```shell
SIGNER_KEY=$(jq -r .private_key crates/core/tests/fixtures/eip712.json) \
  cargo run -p engine-core --example sign_request -- \
  31337 0x5FbDB2315678afecb367f032d93F642f64180aa3 0 1792540800000 order \
  "$(jq -c '.requests[0].body' crates/core/tests/fixtures/eip712.json)"
```

It prints the request body with its `auth` object, whose signature equals the fixture's `signature`.
[`verify_proof`](examples/verify_proof.rs) checks a server's account proof without trusting it.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | `engine/`, `machine/`, `command/`, `event/`, `account`, `market/`, `params/`, `types` | These hold the engine's state, a command's units and the continuation between them, the commands, the events and rejections, accounts, market listings and protocol parameters. |
| Prices and calendars | `price`, `marks`, `session/`, `pre_open/`, `futures`, `benchmark`, `corporate/`, `options/`, `binary/` | These set the reference price from several venues, marks, trading hours, and the pre-open window, after which a market reopens at one price. They also handle futures rolls, benchmark rates, dividends and splits, and option series marked from an underlying's index, a volatility surface and time. Binary options are listed in ladders and settled on the index's average. |
| Orders and charges | `execution/`, `spread_tier/`, `close_spread`, `stress`, `holding_fee/`, `volume_tier/`, `levels/`, `guaranteed_stop/`, `knock_out/` | These place and execute orders, and set spread bands, the cap on a closing spread, stress levels, the profit fee and volume tiers. They also handle take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | `closeout/`, `closeout_index/`, `weekend/`, `portfolio/`, `house_loss/`, `hot_indexes/` | These handle margin and close-out, weekend margin, and portfolio margin, which close-outs, new risk and withdrawals read. They also run the house loss trigger, and the indexes that find the accounts and orders that a price affects. |
| Toxicity | `markouts`, `toxicity/` | These measure the markout of each trade, and build the toxicity score from markouts. |
| Funds and access | `funds`, `financing/`, `deposits/`, `custody_indexes/`, `withdrawal`, `access/`, `auth`, `eip712`, `hybrid`, `session_keys`, `sub_accounts` | These handle deposits, overnight financing, withdrawals and their queue, and the committed indexes of receipts and of the withdrawal queue. They also handle eligibility and screening, signed requests, the ML-DSA-65 half of the operator's signature and session keys. Sub-accounts move funds between an owner's accounts, and share the owner's volume tier, toxicity score and emissions. |
| Operator and governance | `admin/`, `operator_bounds/`, `listing_bounds/`, `notice/`, `governance/`, `election`, `turns/`, `operator_faults`, `protocol/` | These hold operator instructions and their limits, notices, votes, the elected operator, daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | `emissions`, `staking/`, `inputs`, `awards`, `carry/`, `notes/` | These handle MONKEY emissions, stakers' USDC distributions and slashes, and the records of the events that the staking contract and the registry count. Bug bounty awards are paid first from each distribution. They also carry a genesis from another log, and hold senior notes, outside capital lent to the house ahead of the stakers' equity. |
| State tree | `merkle/`, `tracked`, `witness/`, `fixed/`, `bounds/` | These hold the versioned state tree, which a node can feed in parts, and its proofs. They also track changes for the root, build a unit's witness, do fixed-point arithmetic with `exp`, `ln` and the normal distribution at a wider scale, and cap every collection and string that a command carries. |
| Tests | `tests/`, `tests/common/`, `tests/reference/` | These hold the protocol tests by area, their shared harness, and one reference log for each protocol version. |
| Every module | [`src/`](src/) | Each module's documentation, in its file, describes how the module works. |

## Configuration

The crate reads no configuration, and the `sign_request` example reads the account's private key
from `SIGNER_KEY`. The crate has four features:

| Feature | What it does |
| --- | --- |
| `short-turns` | It makes an operator's turn five minutes long instead of a day, for development stacks. |
| `short-horizon` | It sets the dispute's horizon at 2^8 units instead of 2^32, for development stacks. |
| `closeout-oracle` | It adds test hooks that check the close-out, level and trigger indexes against a full scan. The crate's own tests turn it on. |
| `bounds` | It gives the test that checks every collection's cap the shape of the state and the commands. The crate's own tests turn it on. |

**A log written under `short-turns` or `short-horizon` replays only under that feature, and a
production build of the trading server does not compile with either feature.**

## Testing

```shell
cargo test -p engine-core
```

This command runs the unit, protocol and property tests. CI also runs two of them on x86_64 and
aarch64 Linux, because they guard replay:

| Command | What it checks |
| --- | --- |
| `cargo test -p engine-core --test reference_logs` | It replays every log in `tests/reference/`, and fails at the first sequence number whose state root differs from the committed one. It then replays each log unit by unit. Each unit resumes from the continuation's encoding on an engine whose fields outside the state root are dropped and rebuilt. Both replays must give the same roots, events and entry digests. |
| `cargo test -p engine-core --test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |

`scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log.
The latency benchmarks `hot_path_benchmark`, `launch_book_benchmark`, `mass_events_benchmark` and
`portfolio_margin_benchmark` need a quiet machine, and run only when asked. Each gives its command
and budgets in its documentation, such as the hot path's:

```shell
cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1
```

## Adding a protocol version

A change to the engine's state, how the state is serialised, what a command does, or which events a
command emits ships as a new protocol version. Each of these changes the state roots or the events
that an existing log replays to, and `engine replay` rejects a log whose events differ. Every
earlier version's reference log must still replay unchanged.

1. Add the version in code, as the documentation of [`src/protocol.rs`](src/protocol.rs) describes.
2. Write the version's reference session in `examples/reference_log/v<N>.rs`, where `<N>` is the
   version's number. Declare the session in `examples/reference_log/main.rs`, and call its
   `session` function last in `examples/reference_log/late.rs`. The session must activate the new
   version and exercise the rules that the version changes.
3. Write the version's reference log, and then `engine-node`'s, which adds each command's events.
   Neither generator overwrites an existing file.

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   ```

4. Commit both files. The replay tests and CI find them with no other change.

A carried log's genesis carries another log's state. A version that changes its rules also has
`v<N>-carried.jsonl`, whose genesis carries the reference session's state. Given a second path,
`reference_log` writes the newest version's carried log only, and `engine-node`'s writes the node's.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

<!-- prose-check -->
# engine-core

`engine-core` is the deterministic state machine that holds every account and market.

The trading server puts each command that it accepts in order, such as an order, a venue price, a
deposit, a withdrawal, an operator instruction or a clock tick. The engine applies each command to
its state, and returns the events that the command produced. After any command, the engine can
compute the state root, which is a keccak-256 Merkle root over the entire state.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command, and
every amount of money is a fixed-point integer (`Fixed`). Anyone can therefore replay a published
log against the crate, and reproduce every state root that the enclave signed.

`engine-node` runs the engine inside an enclave, which is a virtual machine whose memory the host
cannot read or change, and uses this crate to replay published logs. At regular intervals, the
enclave signs a checkpoint that commits to the state root, and posts it to the vault, which holds
the collateral. [The trading rules](../../docs/trading-rules.md) set out the rules that the engine
enforces, and define the terms that this page uses, such as marks and margin.

## Usage

A caller creates an engine, applies each command in order as a `Sequenced` with its sequence number
(`seq`) and timestamp (`ts`), and reads the state root. The table after it gives other entry points.

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

| Entry point | What it does |
| --- | --- |
| `Engine::account_proof` | It proves an account's balance and positions, and the markets in which it holds positions, against the last state root. `AccountProof::verify` checks the proof against a signed checkpoint's root. The proof's layout lets a Solidity contract check it, as [`src/merkle/mod.rs`](src/merkle/mod.rs) documents. |
| `Engine::quote` | It prices an order with the functions that execute it, without changing the state. |
| `Engine::exit_proof` | It builds the proof that an account presents to the vault's exit, which pays each account if checkpoints stop. |
| `Engine::step` | It runs one unit of a command. A unit is one bounded part of a command's work, such as closing one position after a price move. Commands that move deposits, record votes or carry another log's state run in units too. A unit starts from the state that the root commits to, and from a `Continuation` that holds everything else that a later unit reads. `apply` runs every unit in one call, and [`src/machine/`](src/machine/mod.rs) lists the work that takes one unit at a time. |
| `Engine::claim_at` | It gives the state root and the continuation's hash after a given number of units. A replay dispute, in which two sides disagree about a command, posts this pair as a claim. |
| `Engine::trace_bound` | It gives the most units that a command could take, against the dispute's horizon that the paragraph after this table describes. The figure decides only how much work `apply` does to count a command's units, and never the command's outcome. **The trading server stops sequencing at a tick that the engine rejects at the horizon, or at a command whose catch-up no deferral can move past.** |
| `witness::Witness::step` | It runs one unit from a witness. A witness is the part of the state that the unit reads, together with a proof of that part against the claim's root. `witness::Builder` builds a witness from a whole engine, and [`src/witness/`](src/witness/mod.rs) says what a witness holds and what the step checks and returns. |

Before its own work, a command processes each rollover, weekend closure and corporate action due
since the previous command, and each is a catch-up boundary. Every command must fit the dispute's
horizon of 2^32 units, and the engine keeps the last 4,096 for its end. A command that reaches the
horizon is deferred at its latest boundary or rejected, as
[`src/machine/horizon/`](src/machine/horizon/mod.rs) describes.

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version then current. An old log therefore replays under the rules of
its time. [`src/protocol/versions.rs`](src/protocol/versions.rs) summarises every version.

An activation processes each collection that it changes, such as every account, one record per unit,
and each other step in one unit. The checks read every listed market in one unit, and a custody
finality activation locks its legacy credits in one. The final step makes the version apply and
rebuilds the derived indexes. A replay dispute over an activation therefore narrows to one unit, and
[`src/admin/activation/`](src/admin/activation/mod.rs) lists every step.

Clients sign each request under an EIP-712 domain bound to the chain and the vault, with the
account's next nonce and an expiry at most five minutes ahead.
[Typed data](../../docs/api.md#typed-data) shows the `sign_request` example signing a client request
as a wallet would. The [`verify_proof`](examples/verify_proof.rs) example checks an account proof
from a trading server against a root taken from a signed checkpoint, without trusting the server.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | `engine/`, `machine/`, `command/`, `event/`, `account`, `market/`, `params/`, `types` | These hold the engine's state, a command's units, the commands, the events and rejections, accounts, markets and parameters. |
| Prices and calendars | `price`, `marks`, `session/`, `pre_open/`, `futures`, `benchmark`, `corporate/`, `options/`, `binary/` | These set the reference price from several venues, marks, trading hours and the pre-open window, after which a market reopens at one price. They also roll futures and apply benchmark rates, dividends and splits. Option series are marked from an underlying's index, a volatility surface and time. Binary options are listed in ladders and settled on the index's average. |
| Orders and charges | `execution/`, `spread_tier/`, `close_spread`, `stress`, `holding_fee/`, `volume_tier/`, `levels/`, `guaranteed_stop/`, `knock_out/` | These execute orders, and set the spread bands, the cap on a closing spread, stress levels, the profit fee and volume tiers. They also handle take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | `closeout/`, `closeout_index/`, `weekend/`, `portfolio/`, `house_loss/`, `hot_indexes/` | These handle margin, close-out and weekend margin. Portfolio margin applies to close-outs, to orders that add risk and to withdrawals. They also run the trigger on the house's losses, and the indexes that find the accounts and orders that a price affects. The house is the counterparty to every trade. |
| Toxicity | `markouts`, `toxicity/` | These measure each trade's markout, the index move after it, and build the toxicity score from markouts. |
| Funds and access | `funds`, `financing/`, `deposits/`, `custody_indexes/`, `withdrawal`, `access/`, `auth`, `eip712`, `hybrid`, `session_keys`, `sub_accounts` | These handle deposits, overnight financing, withdrawals and their queue, and the committed indexes of receipts and of the withdrawal queue. They also handle eligibility and screening, signed requests, the post-quantum half of the operator's signature and session keys. Sub-accounts move funds between an owner's accounts, and share the owner's volume tier, toxicity score and emissions. |
| Operator and governance | `admin/`, `operator_bounds/`, `listing_bounds/`, `notice/`, `governance/`, `election`, `turns/`, `operator_faults`, `protocol/` | These hold operator instructions and their limits, notices, votes, the elected operator, daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | `emissions`, `staking/`, `inputs`, `awards`, `carry/`, `notes/` | These handle MONKEY emissions, stakers' USDC distributions and the slashes that lower stakes. They record the events that the staking contract and the operator registry count. Bug bounty awards are paid first from each distribution. A new log's genesis can carry MONKEY entitlements, stakes and awards over from another log. Senior notes are outside capital lent to the house, ahead of the stakers' equity. |
| State tree | `merkle/`, `tracked`, `witness/`, `fixed/`, `bounds/` | These hold the versioned state tree and its proofs, which a trading server can feed in parts. They also track changes for the root and build a unit's witness. Fixed-point arithmetic includes `exp`, `ln` and the normal distribution at a wider scale. Caps limit every collection and string that a command carries. |
| Tests | `tests/`, `tests/common/`, `tests/reference/` | These hold the protocol tests by area, their shared harness, and one reference log for each protocol version. |
| Every module | [`src/`](src/) | Each module's documentation, in its file, describes how the module works. |

## Configuration

The crate reads no configuration, and the `sign_request` example reads the account's private key
from `SIGNER_KEY`. The crate has four features:

| Feature | What it does |
| --- | --- |
| `short-turns` and `short-horizon` | For development stacks, they make an operator's turn five minutes long instead of a day, and the dispute's horizon 2^8 units instead of 2^32. **A log written under either replays only under it, and a production build of the trading server does not compile with either.** |
| `closeout-oracle` | It adds test hooks that check the close-out, level and trigger indexes against a full scan. The crate's own tests turn it on. |
| `bounds` | It adds the JSON shape of every state entry and command. A test uses that shape to confirm that every collection and string has a size limit. The crate's own tests turn it on. |

## Testing

```shell
cargo test -p engine-core
```

This command runs the unit, protocol and property tests. CI also runs two of them on x86_64 and
aarch64 Linux, because they guard replay:

| Command | What it checks |
| --- | --- |
| `cargo test -p engine-core --test reference_logs` | It replays every log in `tests/reference/`, and fails at the first sequence number whose state root differs from the committed one. It then replays each log unit by unit. Each unit resumes from the continuation's encoding, on an engine whose fields outside the state root are dropped and rebuilt. Both replays must give the same roots, events and entry digests, which identify each logged command. `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log. |
| `cargo test -p engine-core --test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |

The latency benchmarks in `tests/` (`hot_path_benchmark`, `launch_book_benchmark`,
`mass_events_benchmark` and `portfolio_margin_benchmark`) run only when asked, and need a quiet
machine. Each one's documentation gives its command and budgets. This command times the hot path,
and prints each latency against its budget:

```shell
cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1
```

## Adding a protocol version

A change to the engine's state, how the state is serialised, what a command does, or which events a
command emits ships as a new protocol version. Any such change alters the state roots or the events
that an existing log replays to, and `engine replay` rejects a log whose events differ from the
engine's. Every earlier version's reference log must still replay unchanged.

1. Add the version in code, as the documentation of [`src/protocol.rs`](src/protocol.rs) describes.
2. Write the version's reference session in `examples/reference_log/v<N>.rs`, where `<N>` is the
   version's number. Declare the module in `examples/reference_log/main.rs`, and call its `session`
   function last in `examples/reference_log/late.rs`. The session must activate the new version and
   exercise the rules that the version changes.
3. Write the version's reference log, then `engine-node`'s, which adds each command's events.
   Neither generator overwrites an existing file.

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   ```

4. Commit both files. The replay tests and CI find them with no other change.

A log's genesis is the commands that open it, and a carried log's genesis carries another log's
state. A version that changes the rules for carried logs also has its own `v<N>-carried.jsonl`. Its
genesis carries the reference session's state under version `<N>`. Given a second path,
`reference_log` also writes this carried log, always under the newest version, and `engine-node`'s
`reference_log` writes the trading server's from it.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

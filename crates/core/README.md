<!-- prose-check -->
# engine-core

`engine-core` is the deterministic state machine that holds every account and market.

The trading server puts the commands that it accepts in sequence. Commands include orders, venue
prices, deposits, withdrawals, operator instructions and clock ticks. The engine applies each
command to its state, and returns the events that the command produced. After any command, the
engine can compute the state root, which is a fingerprint of the entire state. The state root is the
root of a keccak-256 Merkle tree over the state.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command, and
every amount of money is a fixed-point integer (`Fixed`).

`engine-node` runs the engine inside an enclave, and uses this crate to replay published logs. An
enclave is a virtual machine whose memory the host cannot read or change. At regular intervals, the
enclave signs a checkpoint that commits to the state root, and posts it to the vault, which holds
the collateral. Anyone can therefore replay a published log against the crate, and reproduce every
state root that the enclave signed.

[The trading rules](../../docs/trading-rules.md) set out the rules that the engine enforces, and
define terms such as margin and close-out.

## Usage

A caller creates an engine, applies each command in order as a `Sequenced` with its sequence number
(`seq`) and timestamp (`ts`), and reads the state root. The table after the code lists the other
entry points and the crate's examples.

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

| Entry point or example | What it does |
| --- | --- |
| `Engine::account_proof` | It proves an account's balance and positions, and the markets in which the account holds positions, against the last state root. `AccountProof::verify` checks the proof against a signed checkpoint's root. The proof's layout lets a Solidity contract check it, as [`src/merkle/mod.rs`](src/merkle/mod.rs) documents. |
| `Engine::quote` | It prices an order with the functions that execute it, without changing the state. |
| `Engine::exit_proof` | It builds the proof that an account presents to the vault's exit. If the enclave stops posting checkpoints for long enough, anyone can start the exit, which pays each account. |
| `Engine::step` | It runs one unit of a command. A unit is one bounded part of a command's work, such as closing one position after a price move. A unit starts from the state that the root commits to, and from a `Continuation` that holds everything else that a later unit reads. `apply` runs every unit in one call. Commands that finalise or reorganise deposits, apply a passed vote or a due operator election, or carry another log's state also process one record per unit. [`src/machine/`](src/machine/mod.rs) lists the work that takes one unit at a time. |
| `Engine::claim_at` | It gives the state root and the continuation's hash after a given number of units. A replay dispute, in which two sides disagree about a command, posts this pair as a claim. |
| `Engine::trace_bound` | It gives the most units that a command could take. The figure decides only how much work `apply` does to count a command's units, and never the command's outcome. |
| `witness::Witness::step` | It runs one unit from a witness. A witness is the part of the state that the unit reads, together with a proof of that part against the claim's root. `witness::Builder` builds a witness from a whole engine, and [`src/witness/`](src/witness/mod.rs) says what a witness holds and what the step checks and returns. |
| The `sign_request` example | It signs a client request as a wallet would, as [Typed data](../../docs/api.md#typed-data) shows. Clients sign each request under an EIP-712 domain bound to the chain and the vault, with the account's next nonce and an expiry at most five minutes ahead. The example reads the account's private key from `SIGNER_KEY`. |
| The [`verify_proof`](examples/verify_proof.rs) example | It checks an account proof from a trading server against a root taken from a signed checkpoint, without trusting the server. |

Before its own work, a command catches up on each rollover, weekend closure and corporate action due
since the previous command. Each of these is a catch-up boundary. A replay dispute divides a
command's units 16 ways at each of eight levels, so every command must fit a horizon of 2^32 units.
The engine keeps the last 4,096 of those units for the command's end.

A restore point saves the state root and the event stream. The engine keeps one at a command's
start. It also keeps one at the start of each catch-up boundary after the first, while room remains
to recheck the accounts whose orders filled before that boundary. A command goes back to its latest
restore point when it reaches 2^32 less 4,096 units, less any room that the point keeps.

A command that goes back to a boundary's restore point is deferred at that boundary, and the next
command continues from it. Any other command is rejected, as
[`src/machine/horizon/`](src/machine/horizon/mod.rs) describes. **The trading server stops
sequencing at a rejected tick. It also stops at a rejected command whose catch-up cannot be deferred
past its first boundary, because every later command would have to do that work first.**

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version then current. An old log therefore replays under the rules of
its time. [`src/protocol/versions.rs`](src/protocol/versions.rs) summarises every version.

Activating a version can change every record of a collection, such as every account. Each step that
changes a collection processes one record per unit, and every other step finishes within one unit. A
replay dispute over an activation therefore narrows to one unit.
[`src/admin/activation/steps.rs`](src/admin/activation/steps.rs) lists every step.

The checks that run before the change read every listed market in one unit. Activating custody
finality locks, in one unit, the principal of every listed deposit that was credited without a
finality proof. The final step makes the version apply and rebuilds the derived indexes.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | `engine/`, `machine/`, `command/`, `event/`, `account`, `market/`, `params/`, `types` | These hold the engine's state, a command's units, the commands, the events and rejections, accounts, markets and parameters. |
| Prices and calendars | `price`, `marks`, `session/`, `pre_open/`, `futures`, `benchmark`, `corporate/`, `options/`, `binary/` | A mark is the price at which the engine values open positions. These modules set the reference price from several venues, the marks and trading hours. A market passes through the pre-open window before each open of its session and after a rollback, and then reopens at one price. These modules also roll futures and apply dated benchmark rates, dividends and splits. Option series are marked from an underlying's index, a volatility surface and time. Binary options are listed in ladders and settled on the index's average. |
| Orders and charges | `execution/`, `spread_tier/`, `close_spread`, `stress`, `holding_fee/`, `volume_tier/`, `levels/`, `guaranteed_stop/`, `knock_out/` | These execute orders, and set the spread bands, the cap on a closing spread, stress levels, the profit fee and volume tiers. They also handle take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | `closeout/`, `closeout_index/`, `weekend/`, `portfolio/`, `house_loss/`, `hot_indexes/` | The house is the counterparty to every trade. These modules handle margin, close-out and weekend margin. Portfolio margin applies to close-outs, to orders that add risk and to withdrawals. When the house's loss to its clients over the last day passes a threshold, these modules raise every market's stress level. They also hold the indexes that find the accounts and orders that a price affects. |
| Toxicity | `markouts`, `toxicity/` | A markout is the move in the index after a trade. These modules measure each trade's markout, and build the toxicity score from markouts. |
| Funds and access | `funds`, `financing/`, `deposits/`, `custody_indexes/`, `withdrawal`, `access/`, `auth`, `eip712`, `hybrid`, `session_keys`, `sub_accounts` | These handle deposits, overnight financing with a root over each account's charges, and withdrawals and their queue. They keep committed indexes of the receipts that deposit instructions read and of the withdrawal queue that approvals read. They also handle eligibility and screening, signed requests and session keys, and check the half of the operator's signature that uses ML-DSA-65, which is a post-quantum signature scheme. An owner can transfer funds between its accounts, and its sub-accounts share its volume tier, toxicity score and emissions. |
| Operator and governance | `admin/`, `operator_bounds/`, `listing_bounds/`, `notice/`, `governance/`, `election`, `turns/`, `operator_faults`, `protocol/` | These hold operator instructions and their limits, notices, votes, the elected operator, daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | `emissions`, `staking/`, `inputs`, `awards`, `carry/`, `notes/` | These handle MONKEY emissions, stakers' USDC distributions and the slashes that lower stakes. They record the events that the staking contract and the operator registry count. Bug bounty awards are paid first from each distribution. A log's genesis is the commands that open it. A carried log's genesis brings MONKEY entitlements and awards over from another log, and the stakes are then mirrored again from the staking contract. Senior notes are outside capital lent to the house, ahead of the stakers' equity. |
| State tree | `merkle/`, `tracked`, `witness/`, `fixed/`, `bounds/` | These hold the state tree and its proofs. A trading server can feed the tree's versions in parts. These modules also track changes for the root, build a unit's witness, and class each kind of state entry by how a unit may read it. Fixed-point arithmetic includes the exponential, natural logarithm and normal distribution, worked at 18 decimal places before rounding to `Fixed`'s nine. Caps limit every collection and string in a listing, the parameters, a vote or a command, and keep the encoding of every state entry bounded. |
| Tests | `tests/`, `tests/common/`, `tests/reference/` | These hold the protocol tests by area, their shared harness, and one reference log for each protocol version. |
| Every module | [`src/`](src/) | Each module's documentation, in its file, describes how the module works. |

## Configuration

The crate reads no configuration, and has four features:

| Feature | What it does |
| --- | --- |
| `short-turns` and `short-horizon` | `short-turns` makes an operator's turn five minutes long instead of a day. `short-horizon` sets the dispute's horizon at 2^8 units instead of 2^32. Both are for development stacks. **A log written under either feature replays only under that feature, and a production build of the trading server does not compile with either.** |
| `closeout-oracle` | It adds test hooks that check the close-out, level and trigger indexes against a full scan. The crate's own tests turn it on. |
| `bounds` | It adds the JSON shape of every state entry and command. A test uses that shape to confirm that every collection and string has a size limit. The crate's own tests turn it on. |

## Testing

Run these commands from the repository root, with the tools that
[Getting it](../../README.md#getting-it) lists. CI also runs the second and third on x86_64 and
aarch64 Linux, because they guard replay.

| Command | What it does |
| --- | --- |
| `cargo test -p engine-core` | It runs the unit, protocol and property tests. |
| `cargo test -p engine-core --test reference_logs` | It replays every log in `tests/reference/`, and fails at the first sequence number whose state root differs from the committed one. It then replays each log unit by unit. Each unit resumes from the continuation's encoding, on an engine whose fields outside the state root are dropped and rebuilt. Both replays must give the same roots, events and entry digests, which identify each logged command. `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log. |
| `cargo test -p engine-core --test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |
| `cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1` | It times the hot path, and prints each latency against its budget. The latency benchmarks in `tests/` (`hot_path_benchmark`, `launch_book_benchmark`, `mass_events_benchmark` and `portfolio_margin_benchmark`) run only when asked, and need a quiet machine. Each one's documentation gives its command and budgets. |

## Adding a protocol version

A new protocol version is needed for any change to the engine's state or its serialisation, to what
a command does, or to the events that a command emits. Such a change alters the state roots or the
events that an existing log replays to, and `engine replay` rejects a log whose events differ from
the engine's. Every earlier version's reference log must still replay unchanged.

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

A version that changes the rules for carried logs also has its own `v<N>-carried.jsonl`, whose
genesis carries the reference session's state under version `<N>`. When `reference_log` is given a
second path, it also writes this carried log, always under the newest version. `engine-node`'s
`reference_log` then writes the trading server's carried log from it.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

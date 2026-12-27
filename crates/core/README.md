<!-- prose-check -->
# engine-core

`engine-core` is the deterministic state machine that holds every account and market.

This crate is the engine, and [the trading rules](../../docs/trading-rules.md) set out the rules
that it enforces. The trading rules also define the trading terms that this page uses, such as the
index, stress levels and the rollover. `engine-node` builds the trading server, which puts the
commands that it accepts in sequence and runs them through the engine. Commands include these:

- requests that clients sign, such as orders and withdrawals;
- venue prices, and the deposits that the vault records;
- operator instructions and clock ticks.

The engine applies each command to its state, and returns the events that the command produced.
After any command, the engine can compute the state root, which is a fingerprint of the entire
state. The state root is the root of a keccak-256 Merkle tree over the state.

The trading server runs the engine inside an enclave, and uses this crate to replay published logs.
An enclave is a virtual machine whose memory the host cannot read or change. At regular intervals,
the enclave signs a checkpoint that commits to the state root, and posts it to the vault, which
holds the collateral.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command.
Every amount of money is a `Fixed`, which is an integer scaled to nine decimal places. Because the
crate is deterministic, anyone can replay a published log against it, and reproduce every state root
that the enclave signed.

## Usage

A caller creates an engine, applies each command in order, and reads the state root. Each command is
wrapped in a `Sequenced`, which carries its sequence number as `seq` and its timestamp as `ts`.

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

| Entry point or example | What it does |
| --- | --- |
| `Engine::account_proof` | It proves an account's balance and positions, and the markets in which the account holds positions, against the last state root. `AccountProof::verify` checks the proof against a signed checkpoint's root. A Solidity contract can check the proof, as [`src/merkle/mod.rs`](src/merkle/mod.rs) documents. |
| `Engine::quote` | It prices an order with the functions that execute it, without changing the state. |
| `Engine::exit_proof` | It builds the proof that an account presents to the vault's exit. [The trading rules](../../docs/trading-rules.md#deposits-withdrawals-and-the-exit) say when the exit starts and how it pays. |
| `Engine::step` | It runs one unit of a command. A unit is one bounded part of a command's work, such as closing one position after a price move. A unit starts from the state that the root commits to, and from a `Continuation` that holds everything else that a later unit reads. `apply` runs every unit in one call. Several commands process one record per unit, such as those that finalise deposits, apply a chain reorganisation to deposits, apply an operator election that has come due, or carry another log's state. [`src/machine/`](src/machine/mod.rs) lists the work that processes one record per unit. |
| `Engine::claim_at` | It gives the state root and the continuation's hash after a given number of units. A replay dispute, in which two sides disagree about a command, posts this pair as a claim. |
| `Engine::trace_bound` | It gives the most units that a command could take. `apply` counts a command's units only when this figure could approach the horizon, which the paragraphs after this table describe. [`src/machine/horizon/`](src/machine/horizon/mod.rs) gives the exact rule. The figure never changes the command's outcome. |
| `witness::Witness::step` | It runs one unit from a witness. A witness is the part of the state that the unit reads, with a proof of that part against the claim's root. `witness::Builder` builds a witness from a whole engine. [`src/witness/`](src/witness/mod.rs) says what the step checks and returns. |
| The `sign_request` example | It signs a client request as a wallet would, and reads the account's private key from `SIGNER_KEY`. [Signing requests](../../docs/api.md#signing-requests) says how clients sign each request, and shows the example's command and output. |
| The [`verify_proof`](examples/verify_proof.rs) example | It checks an account proof from a trading server against a root taken from a signed checkpoint, without trusting the server. |

Before its own work, a command catches up on each rollover, weekend closure and corporate action due
since the previous command. Each of these is a catch-up boundary. A replay dispute divides a
command's units 16 ways at each of eight levels, so every command must fit a horizon of 2^32 units.
[`src/machine/horizon/`](src/machine/horizon/mod.rs) says when a command is deferred or rejected.

**The trading server stops sequencing at a tick that the engine rejects at the horizon. It also
stops at a rejected command whose catch-up cannot be deferred past its first boundary, because every
later command would have to do that work first.**

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version then current. An old log therefore replays under the rules of
its time. [`src/protocol/versions.rs`](src/protocol/versions.rs) summarises every version.

Activating a version runs the steps in
[`src/admin/activation/steps.rs`](src/admin/activation/steps.rs). A step that walks a collection,
such as every account, processes one record per unit. Every other step finishes within one unit,
such as the checks before the change, which read every listed market. The final step makes the
version apply and rebuilds the derived indexes. A dispute over an activation narrows to one unit.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | [`engine/`](src/engine/mod.rs), [`machine/`](src/machine/mod.rs), [`command/`](src/command/mod.rs), [`event/`](src/event/mod.rs), [`account`](src/account.rs), [`market/`](src/market/mod.rs), [`params`](src/params.rs), [`types`](src/types.rs) | The engine's state, a command's units, the commands, events and rejections, accounts, markets and parameters. |
| Prices and calendars | [`price`](src/price.rs), [`marks`](src/marks.rs), [`session/`](src/session/mod.rs), [`pre_open/`](src/pre_open/mod.rs), [`futures`](src/futures.rs), [`benchmark`](src/benchmark.rs), [`corporate/`](src/corporate/mod.rs), [`options/`](src/options/mod.rs), [`binary/`](src/binary/mod.rs) | The index, position values, trading hours, the pre-open window, futures rolls, dated benchmark rates, dividends and splits, option series and binary options. |
| Orders and charges | [`execution/`](src/execution/mod.rs), [`spread_tier`](src/spread_tier.rs), [`close_spread`](src/close_spread.rs), [`stress`](src/stress.rs), [`holding_fee/`](src/holding_fee/mod.rs), [`volume_tier/`](src/volume_tier/mod.rs), [`levels/`](src/levels/mod.rs), [`guaranteed_stop/`](src/guaranteed_stop/mod.rs), [`knock_out/`](src/knock_out/mod.rs) | Order execution, spread bands, the cap on a closing spread, stress levels, the profit fee, volume tiers, take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | [`closeout/`](src/closeout/mod.rs), [`closeout_index/`](src/closeout_index/mod.rs), [`weekend/`](src/weekend/mod.rs), [`portfolio/`](src/portfolio/mod.rs), [`house_loss/`](src/house_loss/mod.rs), [`hot_indexes/`](src/hot_indexes/mod.rs) | Margin, close-out, weekend margin, portfolio margin for close-outs, orders that add risk and withdrawals, the stress trigger on the house's losses, and the lookups that find what a price affects. |
| Toxicity | [`markouts`](src/markouts.rs), [`toxicity/`](src/toxicity/mod.rs) | Each trade's markout, and the toxicity score built from markouts. |
| Funds and access | [`funds`](src/funds.rs), [`financing/`](src/financing/mod.rs), [`deposits`](src/deposits.rs), [`custody_indexes/`](src/custody_indexes/mod.rs), [`withdrawal`](src/withdrawal.rs), [`access/`](src/access/mod.rs), [`auth`](src/auth.rs), [`eip712`](src/eip712.rs), [`hybrid`](src/hybrid.rs), [`session_keys`](src/session_keys.rs), [`sub_accounts`](src/sub_accounts.rs) | Deposits, overnight financing, withdrawals and their queue, the committed custody indexes, eligibility and screening, signed requests, the ML-DSA-65 half of the operator's signature, session keys and sub-accounts. |
| Operator and governance | [`admin/`](src/admin/mod.rs), [`operator_bounds/`](src/operator_bounds/mod.rs), [`listing_bounds`](src/listing_bounds.rs), [`notice`](src/notice.rs), [`governance/`](src/governance/mod.rs), [`election`](src/election.rs), [`turns`](src/turns.rs), [`operator_faults`](src/operator_faults.rs), [`protocol`](src/protocol.rs) | Operator instructions and their limits, notices, votes, the elected operator, the operators' daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | [`emissions`](src/emissions.rs), [`staking`](src/staking.rs), [`inputs`](src/inputs.rs), [`awards`](src/awards.rs), [`carry/`](src/carry/mod.rs), [`notes/`](src/notes/mod.rs) | MONKEY emissions, staking and its USDC distributions, the records of contract events, bug bounty awards, MONKEY entitlements and awards carried over from another log with the stakes copied again from the staking contract's events, and senior notes. |
| State tree | [`merkle/`](src/merkle/mod.rs), [`tracked`](src/tracked/mod.rs), [`witness/`](src/witness/mod.rs), [`fixed/`](src/fixed/mod.rs), [`bounds/`](src/bounds/mod.rs) | The state tree and its proofs, change tracking, a unit's witness, fixed-point arithmetic, and the caps on every collection and string that a listing, the parameters, a vote or a command carries. |
| Every module | [`src/`](src/) | Each module's documentation describes how the module works. |

## Configuration

The crate reads no configuration, and has four features:

| Feature | What it does |
| --- | --- |
| `short-turns` and `short-horizon` | `short-turns` makes an operator's turn five minutes long instead of a day. `short-horizon` sets the dispute's horizon at 2^8 units instead of 2^32. Both are for development stacks. **A log written under either feature replays only under that feature, and a production build of the trading server does not compile with either.** |
| `closeout-oracle` | It adds test hooks that check the close-out, level and trigger indexes against a full scan. The crate's own tests turn it on. |
| `bounds` | It adds the JSON shape of every state entry and command. A test uses that shape to confirm that every collection and string has a size limit. The crate's own tests turn it on. |

## Testing

Run these commands from the repository root, with the tools that
[Getting it](../../README.md#getting-it) lists. CI also runs the `reference_logs` and `invariants`
tests on x86_64 and aarch64 Linux, because they guard replay.

| Command | What it does |
| --- | --- |
| `cargo test -p engine-core` | It runs the unit tests, the property tests and the protocol tests. `tests/` holds the protocol tests by area, with their shared harness in `tests/common/`. |
| `cargo test -p engine-core --test reference_logs` | `tests/reference/` holds one reference log for each protocol version. The test replays every log whole, and then unit by unit. Each unit resumes from the continuation's encoding, on an engine whose fields outside the state root are dropped and rebuilt. The test fails at the first state root, event or entry digest that differs from the log's. `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log. |
| `cargo test -p engine-core --test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |
| `cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1` | It times the hot path, and prints each latency against its budget. |

The latency benchmarks in `tests/` are `hot_path_benchmark`, `launch_book_benchmark`,
`mass_events_benchmark` and `portfolio_margin_benchmark`. They are ignored by default, so each
command passes `--ignored`. They need a quiet machine, and each one's documentation gives its
command and budgets.

## Adding a protocol version

A new protocol version is needed for any change to the engine's state or its serialisation, to what
a command does, or to the events that a command emits. Such a change alters the state roots or the
events that an existing log replays to, and the trading server's `engine replay` command rejects a
log whose events differ. Every earlier version's reference log must still replay unchanged.

1. Add the version in code, as the documentation of [`src/protocol.rs`](src/protocol.rs) describes.
2. Write the version's reference session in `examples/reference_log/v<N>.rs`, where `<N>` is the
   new version's number. Declare the module in `examples/reference_log/main.rs`, and call its
   `session` function last in `examples/reference_log/late.rs`. The session must activate the new
   version and exercise the rules that the version changes.
3. Write the version's reference log, then `engine-node`'s, which adds each command's events.
   Neither generator overwrites an existing file.

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   ```

   `<N>` is the new version's number, as in step 2.
4. Commit both files. The replay tests and CI find them with no other change.

A log's genesis is the commands that open it, and a carried log's genesis carries another log's
state. A version that changes the rules for carried logs also has its own `v<N>-carried.jsonl`,
whose genesis carries the reference session's state under the newest version. For such a version,
give step 3's first command `crates/core/tests/reference/v<N>-carried.jsonl` as a second path. Then
run step 3's second command again, with `-carried` added to both of its file names.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

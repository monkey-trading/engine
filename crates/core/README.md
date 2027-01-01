<!-- prose-check -->
# engine-core

`engine-core` is the deterministic state machine that holds every account and market.

This crate is the engine, and [the trading rules](../../docs/trading-rules.md) set out the rules
that it enforces. The trading rules also define terms such as margin, the index, stress levels and
the rollover. `engine-node` builds the trading server, which puts the commands that it accepts in
sequence, runs them through the engine, and publishes them in a public log. Commands include these:

- requests that clients sign, such as orders and withdrawals;
- venue prices, and deposits into the vault, which is the contract that holds the collateral;
- operator instructions and clock ticks.

The engine applies each command to its state, and returns the events that the command produced.
After any command, the engine can compute the state root, which is a fingerprint of the entire
state. The state root is the root of a keccak-256 Merkle tree over the state.

The trading server runs the engine inside an enclave, which is a virtual machine whose memory the
host cannot read or change. At regular intervals, the enclave signs a checkpoint that commits to the
state root. The trading server posts each checkpoint to the vault.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command.
Every amount of money is a `Fixed`, which is an integer scaled to nine decimal places. Because the
crate is deterministic, anyone can replay a published log and reproduce every state root that the
enclave signed. The `engine replay` subcommand, which `engine-node` builds, performs that replay.

## Usage

A caller creates an engine, applies each command in order, and reads the state root. Each command is
wrapped in a `Sequenced`, which carries its sequence number as `seq` and its timestamp as `ts`. The
engine runs a command in units, and a unit is one bounded part of the command's work.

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
| `Engine::step` | It runs one unit of a command, such as closing one position after a price move. A unit starts from the state that the root commits to, and from a `Continuation` that holds everything else that a later unit reads. `apply` runs every unit in one call. Several commands process one record per unit. Examples are those that finalise deposits, apply a chain reorganisation to deposits, apply an operator election that has come due, or carry another log's state. [`src/machine/`](src/machine/mod.rs) lists the work that processes one record per unit. |
| `Engine::claim_at` | It gives the state root and the continuation's hash after a given number of units. A replay dispute, in which two sides disagree about a command, posts this pair as a claim. |
| `Engine::trace_bound` | It gives the most units that a command could take. `apply` uses the figure only to decide whether to count a command's units, as [`src/machine/horizon/mod.rs`](src/machine/horizon/mod.rs) describes. The figure never changes the command's outcome. |
| `witness::Witness::step` | It runs one unit from a witness. A witness is the part of the state that the unit reads, with a proof of that part against the claim's root. `witness::Builder` builds a witness from a whole engine. [`src/witness/`](src/witness/mod.rs) says what the step checks and returns. |
| `guest::run` | It is the step that the replay dispute's guest runs. The guest is the program that a zero-knowledge virtual machine runs to prove one unit of a command, and the proof shows that the unit takes the state of the claim before it to the state of the claim after it. `guest::run` takes the unit's witness and the list that each side posted, which names the accounts and the keys of other walked collections that the side says the unit reads. It returns the statement that a proof of the unit makes public. `guest::Inputs` follows a replay of a log and builds the guest's input and statement for each unit that its caller names. [guest/README.md](../../guest/README.md) describes the guest. |
| The `sign_request` example | It signs a client request as a wallet would, and reads the account's private key from `SIGNER_KEY`. [Signing requests](../../docs/api.md#signing-requests) says how clients sign each request. The [Typed data](../../docs/api.md#typed-data) section of the API reference shows the example's command and describes the example's output. |
| The [`verify_proof`](examples/verify_proof.rs) example | It checks an account proof from a trading server against a root taken from a signed checkpoint, without trusting the server. |

Before its own work, a command catches up on each rollover, weekend closure and corporate action due
since the previous command. Each of these is a catch-up boundary. Every command's units must fit a
fixed horizon of 2^32. The engine either defers a command that would pass it at a catch-up boundary,
for the next command to continue, or rejects it.
[`src/machine/horizon/mod.rs`](src/machine/horizon/mod.rs) states the rules.

**The trading server stops sequencing when the engine rejects a tick at the horizon, or a command
whose catch-up cannot be deferred past its first boundary. In both cases, every later command would
have to do the same work first.**

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version then current. An old log therefore replays under the rules of
its time. [`src/protocol/versions.rs`](src/protocol/versions.rs) summarises every version.

An activation runs as migration steps. A step that processes a whole collection takes one record per unit.
Every other step, including the checks that read every listed market, finishes within one unit, so a dispute
over an activation narrows to one unit. [`src/admin/activation/steps.rs`](src/admin/activation/steps.rs) lists
every step. The last step applies the version and rebuilds the indexes derived from the state.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | [`engine/`](src/engine/mod.rs), [`machine/`](src/machine/mod.rs), [`command/`](src/command/mod.rs), [`event/`](src/event/mod.rs), [`account`](src/account.rs), [`market/`](src/market/mod.rs), [`params`](src/params.rs), [`types`](src/types.rs) | These modules hold the engine's state, a command's units, the commands, the events and rejections, accounts, markets and parameters. |
| Prices and calendars | [`price`](src/price.rs), [`marks`](src/marks.rs), [`session/`](src/session/mod.rs), [`pre_open/`](src/pre_open/mod.rs), [`futures`](src/futures.rs), [`benchmark`](src/benchmark.rs), [`corporate/`](src/corporate/mod.rs), [`options/`](src/options/mod.rs), [`binary/`](src/binary/mod.rs) | These modules set the index from the quotes of the sources that each listing names. They also set the mark prices at which open positions are valued, trading hours and the pre-open window. They roll futures, and apply dated benchmark rates, dividends and splits. They list and price option series and binary options. |
| Orders and charges | [`execution/`](src/execution/mod.rs), [`spread_tier`](src/spread_tier.rs), [`close_spread`](src/close_spread.rs), [`stress`](src/stress.rs), [`holding_fee/`](src/holding_fee/mod.rs), [`volume_tier/`](src/volume_tier/mod.rs), [`levels/`](src/levels/mod.rs), [`guaranteed_stop/`](src/guaranteed_stop/mod.rs), [`knock_out/`](src/knock_out/mod.rs) | These modules execute orders, and set the spread bands, the cap on a closing spread, stress levels, the profit fee and volume tiers. They also handle take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | [`closeout/`](src/closeout/mod.rs), [`closeout_index/`](src/closeout_index/mod.rs), [`weekend/`](src/weekend/mod.rs), [`portfolio/`](src/portfolio/mod.rs), [`house_loss/`](src/house_loss/mod.rs), [`hot_indexes/`](src/hot_indexes/mod.rs) | The house is the counterparty to every trade. These modules handle margin, close-out, weekend margin, portfolio margin and the stress trigger on the house's losses. Close-outs, orders that add risk and withdrawals all use portfolio margin. These modules also keep the indexes that find what a price affects. |
| Toxicity | [`markouts`](src/markouts.rs), [`toxicity/`](src/toxicity/mod.rs) | A markout is the move in the index after a trade. These modules measure each trade's markout, and build the toxicity score from markouts. |
| Funds and access | [`funds`](src/funds.rs), [`financing/`](src/financing/mod.rs), [`deposits`](src/deposits.rs), [`custody_indexes/`](src/custody_indexes/mod.rs), [`withdrawal`](src/withdrawal.rs), [`access/`](src/access/mod.rs), [`auth`](src/auth.rs), [`eip712`](src/eip712.rs), [`hybrid`](src/hybrid.rs), [`session_keys`](src/session_keys.rs), [`sub_accounts`](src/sub_accounts.rs) | These modules handle deposits, overnight financing, withdrawals and their queue, and the indexes of deposit receipts and queued withdrawals that the state root commits to. Deposit instructions read the receipts index, and withdrawal approvals read the queue index. These modules also handle eligibility and screening, signed requests, session keys and sub-accounts. The operator signs its instructions with ECDSA, and also with the post-quantum ML-DSA-65 scheme. The `hybrid` module checks the ML-DSA-65 signature. |
| Operator and governance | [`admin/`](src/admin/mod.rs), [`operator_bounds/`](src/operator_bounds/mod.rs), [`listing_bounds`](src/listing_bounds.rs), [`notice`](src/notice.rs), [`governance/`](src/governance/mod.rs), [`election`](src/election.rs), [`turns`](src/turns.rs), [`operator_faults`](src/operator_faults.rs), [`protocol`](src/protocol.rs) | These modules hold operator instructions and their limits, notices, votes, the elected operator, the operators' daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | [`emissions`](src/emissions.rs), [`staking`](src/staking.rs), [`inputs/`](src/inputs/mod.rs), [`awards`](src/awards.rs), [`carry/`](src/carry/mod.rs), [`notes/`](src/notes/mod.rs) | These modules handle MONKEY emissions, staking, the slashes that lower a staker's stake, and the USDC distributions to stakers. They count and hash the chain events a log uses. Each contract keeps the same count and hash of its own events. These modules also pay bug bounty awards. A log's genesis is the commands that open it. A carried log's genesis copies MONKEY entitlements, the emission schedule and bug bounty awards from a checkpoint of another log. The engine then rebuilds each stake from the staking contract's events. Senior notes are outside capital lent to the house, ahead of the stakers' equity. |
| State tree | [`merkle/`](src/merkle/mod.rs), [`tracked/`](src/tracked/mod.rs), [`witness/`](src/witness/mod.rs), [`guest/`](src/guest/mod.rs), [`fixed/`](src/fixed/mod.rs), [`bounds/`](src/bounds/mod.rs) | These modules hold the state tree and its proofs, track changes for the root, build a unit's witness, and run the step that the replay dispute's guest runs, `guest::run`. The tree keeps versions, and a trading server can send it changes in parts. The fixed-point maths includes the exponential, the natural logarithm and the normal distribution. These work at 18 decimal places before rounding to `Fixed`'s nine. Caps limit every collection and string that a listing, the parameters, a vote or a command carries. |
| Every module | [`src/`](src/) | Each module's documentation describes how the module works. |

## Configuration

The crate reads no configuration, and has four features:

| Feature | What it does |
| --- | --- |
| `short-turns` and `short-horizon` | `short-turns` makes an operator's turn five minutes long instead of a day. `short-horizon` sets the dispute's horizon at 2^8 units instead of 2^32. Both are for development stacks. **A log written under either feature replays only under that feature, and a production build of the trading server does not compile with either.** |
| `closeout-oracle` | It adds test hooks that check the close-out, level and trigger indexes against a full scan. The crate's own tests turn it on. |
| `bounds` | It generates JSON schemas of every state entry and command. A test reads those schemas to confirm that every collection and string has a size limit. The crate's own tests turn it on. |

## Testing

Run these commands from the repository root, with the tools that
[Getting it](../../README.md#getting-it) lists. CI also runs the `reference_logs` and `invariants`
tests on x86_64 and aarch64 Linux, because they guard replay.

| Command | What it does |
| --- | --- |
| `cargo test -p engine-core` | It runs the unit tests, the property tests and the protocol tests. `tests/` holds the protocol tests by area, with their shared harness in `tests/common/`. |
| `cargo test -p engine-core --test reference_logs` | `tests/reference/` holds one reference log for each protocol version. The test runs every log command by command, and fails at the first sequence number whose state root differs from the log's. It then runs each log one unit at a time. Each unit resumes from an encoded copy of the continuation, on an engine whose fields outside the state root are dropped and rebuilt from the state. Each unit-by-unit run must give the log's roots, and the same events and entry digests as the command-by-command run. An entry digest is the hash that identifies a command's log entry, including the events that the command produced. `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log. |
| `cargo test -p engine-core --test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |
| `cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1` | It times the hot path, prints each latency against its budget, and fails when a latency is over its budget. The latency benchmarks in `tests/` include `hot_path_benchmark`, `launch_book_benchmark`, `mass_events_benchmark`, `portfolio_margin_benchmark` and `binaries_benchmark`. They are ignored by default, so each benchmark's `cargo test` line passes `--ignored`. They need a quiet machine. Each one's documentation gives its command, and its budgets where it has any. |

## Adding a protocol version

A new protocol version is needed for any change to the engine's state or its serialisation, to what
a command does, or to the events that a command emits. Such a change alters the state roots or the
events that an existing log replays to. `engine replay` rejects a log whose events differ from those
that the engine emits. Every earlier version's reference log must still replay unchanged.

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

   `<N>` is the new version's number, as in step 2. A version that changes the rules for carried
   logs also has a carried reference log, whose genesis carries the reference session's state under
   version `<N>`. For such a version, run these commands in place of the block above:

   ```shell
   cargo run -p engine-core --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/core/tests/reference/v<N>-carried.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>-carried.jsonl crates/node/tests/reference/v<N>-carried.jsonl
   ```

   A trading server runs under vault custody, where the vault contract holds deposits, or under mock
   custody for development. Under vault custody, each deposit reaches the engine as a custody
   receipt, the vault's record of the deposit. Under vault custody, the trading server also records
   a command, `RequireDepositReceipts`, in the log. From that command on, the log accepts deposits
   only as custody receipts.

   A version that changes any rule that such a log runs under, even one that is not about receipts,
   also has a vault reference log. That log starts afresh, records `RequireDepositReceipts` and
   activates version `<N>` over custody receipts. For such a version, run these commands in place of
   the first block of this step:

   ```shell
   cargo run -p engine-core --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl --vault crates/core/tests/reference/v<N>-vault.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>-vault.jsonl crates/node/tests/reference/v<N>-vault.jsonl
   ```

   For a version that has both a carried log and a vault log, run these commands instead:

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl \
     crates/core/tests/reference/v<N>-carried.jsonl --vault crates/core/tests/reference/v<N>-vault.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>-carried.jsonl crates/node/tests/reference/v<N>-carried.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>-vault.jsonl crates/node/tests/reference/v<N>-vault.jsonl
   ```
4. Commit every file that step 3 wrote. The replay tests and CI find them with no other change.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

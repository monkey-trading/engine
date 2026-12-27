<!-- prose-check -->
# engine-core

`engine-core` is the deterministic state machine that holds every account and market and enforces
the trading rules.

It takes the commands that the trading server has put in order, such as orders, venue prices,
deposits, withdrawals, operator instructions and clock ticks. It applies each command to its state,
and returns the events that the command produced. After any command it can compute the state root,
a keccak-256 Merkle root over the entire state.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server gives each command, and
every amount of money is a fixed-point integer (`Fixed`). Anyone can therefore replay a published
log against the crate, and reproduce every state root that the enclave signed.

`engine-node` runs the engine inside the enclave, and replays published logs with it.
[The trading rules](../../docs/trading-rules.md) set out the rules that the engine enforces.

## Usage

A caller creates an engine, applies each command in order, and reads the state root. The table
after the example lists the other entry points.

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

| Entry point | What it does |
| --- | --- |
| `Engine::account_proof` | It proves an account's balance and positions, and the markets it holds positions in, against the last state root. `AccountProof::verify` checks such a proof against a root from a signed checkpoint. `src/merkle/mod.rs` documents the proof's layout, which suits a Solidity verifier. |
| `Engine::quote` | It prices an order with the functions that execute it, without changing state. |
| `Engine::exit_proof` | It builds the proof that an account presents to the vault's exit. |
| `Engine::step` | It runs one unit of a command. A unit is one bounded part of a long operation, such as closing one position when a price move leaves many accounts below their close-out level. Custody, governance and carry commands run in units too, such as one receipt of a frontier advance or one move of a reorganisation. A unit starts from the state that the root commits, and from a `Continuation` that holds everything else a later unit reads. `apply` runs the same units in one call. |
| `Engine::claim_at` | It gives the state root and the continuation's hash at a unit, which a replay dispute posts. |
| `Engine::trace_bound` | It bounds a command's units, against the dispute's horizon that the next paragraphs describe. The bound decides when `apply` counts a command's units, but never the command's outcome. [`src/machine/horizon/`](src/machine/horizon/mod.rs) gives the horizon's full rules. |
| `witness::Witness::step` | It runs one unit from a witness. A witness is the part of the state that the unit reads, with the part of the state tree that proves it against the claim's root. `witness::Builder` builds a witness from a whole engine. |

Every command must fit the dispute's horizon of 2^32 units, and the engine keeps the last 4,096 for
the command's end. A catch-up boundary is a rollover, weekend closure or corporate action that falls
due before a command's own work. A command that reaches the horizon, less those 4,096 units, goes
back to a restore point. A catch-up is deferred at its latest boundary that kept one, and any other
command is rejected. The trading server stops at a rejected tick.

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version in force at that point. An old log therefore replays under
the rules that applied when it was written. [`src/protocol/versions.rs`](src/protocol/versions.rs)
lists every version with a summary of its changes.

An activation that changes existing state, such as every account, runs in units of one record each.
A replay dispute over an activation can therefore be narrowed to one unit. Three steps run as one
unit each. They are the checks that read every listed market, a custody finality activation's lock
of the legacy deposits it lists, and the final step that puts the version in force.

Clients sign each request under an EIP-712 domain bound to the chain and the vault, with the
account's next nonce and an expiry no more than five minutes ahead. The `sign_request` example signs
the first request in the signing fixture as a wallet would:

```shell
SIGNER_KEY=$(jq -r .private_key crates/core/tests/fixtures/eip712.json) \
  cargo run -p engine-core --example sign_request -- \
  31337 0x5FbDB2315678afecb367f032d93F642f64180aa3 0 1792540800000 order \
  "$(jq -c '.requests[0].body' crates/core/tests/fixtures/eip712.json)"
```

It prints the request body with its `auth` object, whose signature equals the fixture's `signature`.
The `verify_proof` example checks an account proof against a root without trusting the server.

## Layout

Each module's own documentation describes how it works.

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | `engine/`, `machine/`, `command/`, `event/`, `account`, `market/`, `params/`, `types` | The engine's state, a command's units and the continuation between them, commands, events and rejections, accounts, markets and protocol parameters. |
| Prices and calendars | `price`, `marks`, `session/`, `pre_open/`, `futures`, `benchmark`, `corporate/`, `options/`, `binary/` | The reference price from several venues, marks, trading hours, the pre-open window, futures rolls, benchmark rates, dividends and splits, option series and binary options. |
| Orders and charges | `execution/`, `spread_tier/`, `close_spread`, `stress`, `holding_fee/`, `volume_tier/`, `levels/`, `guaranteed_stop/`, `knock_out/` | Order placement and execution, spread bands, the cap on a closing spread, stress levels, the profit fee, volume tiers, take profit and stop loss, guaranteed stops and knock-outs. |
| Risk | `closeout/`, `closeout_index/`, `weekend/`, `portfolio/`, `house_loss/`, `hot_indexes/` | Margin and close-out, weekend margin, portfolio margin, the house loss trigger, and the indexes that find the accounts and orders that a price affects. |
| Toxicity | `markouts`, `toxicity/` | The markout of each trade, and the toxicity score built from markouts. |
| Funds and access | `funds`, `financing/`, `deposits/`, `custody_indexes/`, `withdrawal`, `access/`, `auth`, `eip712`, `hybrid`, `session_keys`, `sub_accounts` | Deposits and the committed indexes of their receipts, overnight financing, withdrawals and their queue, screening, signed requests, the ML-DSA-65 half of the operator's signature, session keys and sub-accounts. |
| Operator and governance | `admin/`, `operator_bounds/`, `listing_bounds/`, `notice/`, `governance/`, `election`, `turns/`, `operator_faults`, `protocol/` | Operator instructions and their bounds, notices, votes, the elected operator, daily turns, fault penalties and protocol versions. |
| MONKEY and house capital | `emissions`, `staking/`, `inputs`, `awards`, `carry/`, `notes/` | MONKEY emissions, stakers' USDC distributions and slashes, the records of mirrored events, bug bounty awards, a genesis carried from another log, and senior notes. |
| State tree | `merkle/`, `tracked`, `witness/`, `fixed/`, `bounds/` | The versioned state tree and its proofs, change tracking for the root, a unit's witness, fixed-point arithmetic, and the caps that keep each leaf's encoding bounded. |
| Tests | `tests/`, `tests/common/`, `tests/reference/` | The protocol tests, grouped by area, their shared harness, and one reference log for each protocol version. |

## Configuration

The crate reads no configuration, and the `sign_request` example reads the account's private key
from `SIGNER_KEY`. The crate has three features:

- `short-turns` makes an operator's turn five minutes long instead of a day, for development stacks.
- `short-horizon` sets the dispute's horizon at 2^8 units instead of 2^32, for development stacks.
- `closeout-oracle` adds test hooks that check the close-out, level and trigger indexes against a
  full scan. The crate's own tests turn it on.

**A log written under `short-turns` or `short-horizon` replays only under that feature, and a
production build of the trading server rejects both.**

## Testing

```shell
cargo test -p engine-core
```

This command runs the unit, protocol and property tests. CI also runs two of them on x86_64 and
aarch64 Linux, because they guard replay:

| Test | What it checks |
| --- | --- |
| `--test reference_logs` | It replays every log in `tests/reference/`, and fails at the first sequence number whose state root differs from the committed one. It then replays each log unit by unit, each unit resumed from the continuation's encoding, to the same roots, events and entry digests. `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes a reference log. |
| `--test invariants` | It runs 1,024 generated sessions from a fixed seed, and checks the accounting invariants after every command. |

The latency benchmarks are ignored by default and need a quiet machine. `hot_path_benchmark`,
`launch_book_benchmark`, `mass_events_benchmark` and `portfolio_margin_benchmark` in `tests/` each
give their command and budgets in their documentation. For example, this command times the hot path:

```shell
cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1
```

## Adding a protocol version

A change to the engine's state, its serialisation, what a command does, or the events that a command
emits ships as a new protocol version. Every earlier version's reference log must still replay
unchanged, and `engine replay` rejects a log whose events differ from those the engine emits.

1. Add the version in code, as the documentation of [`src/protocol.rs`](src/protocol.rs) describes.
2. Write its reference session in `examples/reference_log/v<N>.rs`, where `<N>` is its number.
   Declare it in `main.rs`, and call its `session` function at the end of `session.rs`.
3. Write its reference log, then `engine-node`'s, which adds each command's events. The generator
   rejects an existing file. Commit both, and the replay tests and CI find them with no other change.

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   ```

A version that changes a carried log's rules also has `v<N>-carried.jsonl`, whose genesis carries
the reference session's state. `reference_log` writes it when given its path after the first, and
`engine-node`'s from it.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

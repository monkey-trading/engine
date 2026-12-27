# engine-core

The deterministic state machine that holds every account and market and enforces the trading rules.

`engine-core` is the engine itself. It takes the commands that the trading server has put in
order, such as orders, venue prices, deposits, withdrawals, operator instructions and clock ticks.
It applies each command to its state and returns the events that the command produced. After any
command it can compute the state root, a keccak-256 Merkle root over the entire state.

The crate performs no input or output. It reads no clock, uses no random numbers and does no
floating-point arithmetic. Time enters only as the timestamp that the server stamps on each
command, and every amount of money is a fixed-point integer (`Fixed`). Anyone can therefore replay
a published log against the crate and reproduce every state root that the enclave signed.

`engine-node` runs the engine inside the enclave and replays published logs with it.
[The trading rules](../../docs/trading-rules.md) set out the rules that the engine enforces.

## Usage

A caller creates an engine, applies each sequenced command in order, and reads the state root:

```rust
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};

let mut engine = Engine::new();
let events = engine.apply(&Sequenced { seq: 0, ts: 0, cmd: Command::Tick })?;
let root = engine.state_root();
```

The other entry points are on `Engine` too:

- `Engine::account_proof` proves an account's balance and positions, and the markets it holds
  positions in, against the last state root. `AccountProof::verify` checks such a proof against a
  root taken from a signed checkpoint. The layout suits a Solidity verifier, and
  `src/merkle/mod.rs` documents it.
- `Engine::quote` prices an order with the same functions that execute it, without changing state.
- `Engine::exit_proof` builds the proof that an account presents to the vault's exit.
- `Engine::step` runs one unit of a command. A long operation takes many units, such as closing
  out every account that a price move leaves below its close-out level. Each unit is one bounded
  part of the operation, such as closing one position. A unit starts from the state that the state
  root commits and from a `Continuation`, which holds everything else that a later unit reads.
  `Engine::claim_at` gives the state root and the continuation hash at a step, which a replay
  dispute posts. `apply` runs the same units, all in one call.
- `witness::Witness::step` runs one unit from a witness instead of the whole state. A witness is the part of the
  state that the unit reads for the addresses the two sides of a dispute list. It comes with the part of the state
  tree that proves it against the claim's root. The step checks the witness, runs the unit and gives the claim
  after it. `witness::Builder` builds a witness from a whole engine.

Every command must fit the dispute's horizon of 2^32 units, and the engine keeps the last 4,096 of
them for a command's end. Before its own work, a command catches up on the rollovers, weekend
closures and corporate actions due since the command before it. Each of those is a catch-up
boundary.

A restore point saves the state root and the event stream at one place in a command. The engine
keeps one before the command starts, and can keep one at the start of each catch-up boundary after
the first.

A command that reaches 2^32 less 4,096 units goes back to a restore point (`src/machine/horizon/`).
When its catch-up kept a boundary's restore point, the command goes back to the latest one and is
deferred there. The next command goes on from that boundary. Any other command goes back to its
start and is rejected.

A deferred command first checks each account whose order filled in an earlier boundary. A boundary's
restore point therefore keeps 4,096 units of room for each such account. The engine keeps the point
only where the units taken so far leave that room. While that point is the latest, the command goes
back that much earlier.

The trading server stops at a rejected tick. It also stops at a rejected command whose catch-up no
deferral can move past its first boundary. Every later command would meet the same work first.

`apply` counts a command's units when `Engine::trace_bound` says they could reach a sixteenth of the
horizon. It also counts them when the bound could reach the fewest units at which the command can go
back, where that is lower. Where the bound keeps the command from going back at all, `apply` counts
the units as it runs them. Otherwise it counts them first on a copy of the engine. The bound decides
what a command costs, never its outcome.

The rules are versioned. A log activates each protocol version at a recorded sequence number, and
each command applies under the version in force at that point. An old log therefore replays under
the rules that applied when it was written. [`src/protocol/versions.rs`](src/protocol/versions.rs)
lists every version with a summary of its changes. Activating a version can also change state that
already exists, such as every account or every market. `Engine::step` runs an activation in units,
and each pass over such a collection takes one record per unit: one account, one market, or one
entry of another collection. Three steps run as one unit each. The checks before the change read
every listed market. A custody finality activation locks every legacy deposit it lists. The final
step puts the version in force and rebuilds the derived indexes. A replay dispute over an
activation can therefore be narrowed to one unit, which is one record unless it is one of those
three steps.

Clients sign each request under an EIP-712 domain bound to the chain and the vault, with the
account's next nonce and an expiry no more than five minutes ahead. The `sign_request` example signs
a request as a wallet would. Run on the first request in the signing fixture, it prints the request
body with its `auth` object added:

```shell
SIGNER_KEY=$(jq -r .private_key crates/core/tests/fixtures/eip712.json) \
  cargo run -p engine-core --example sign_request -- \
  31337 0x5FbDB2315678afecb367f032d93F642f64180aa3 0 1792540800000 order \
  "$(jq -c '.requests[0].body' crates/core/tests/fixtures/eip712.json)"
```

The signature in the output equals the fixture's `signature` for that request. The
`verify_proof` example, documented in `examples/verify_proof.rs`, checks an account proof from a
server against a root without trusting the server.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| State and dispatch | `engine/`, `machine/`, `command/`, `event/`, `account`, `market/`, `params/`, `types` | The engine's state, a command's phases as resumable units with the continuation between them, the commands it accepts, the events and refusals it returns, accounts, market listings and protocol parameters |
| Prices and calendars | `price`, `marks`, `session/`, `pre_open/`, `futures`, `benchmark`, `corporate/`, `options/`, `binary/` | The multi-venue reference price, marks, trading hours, the pre-open window a market reopens through at each open and after a rollback, at one price, futures rolls, dated benchmark rates, dividends and splits, option series, whose mark the engine derives from an underlying's index, a volatility surface and time, and binary options, yes/no bets the engine lists in ladders and settles on the index's average |
| Orders and charges | `execution/`, `spread_tier/`, `close_spread`, `stress`, `holding_fee/`, `volume_tier/`, `levels/`, `guaranteed_stop/`, `knock_out/` | Order placement and execution, spread bands, the closing spread cap, stress levels, the profit fee, volume tiers, take profit and stop loss, guaranteed stops and knock-outs |
| Risk | `closeout/`, `closeout_index/`, `weekend/`, `portfolio/`, `house_loss/`, `hot_indexes/` | Margin and close-out, weekend margin, portfolio margin, which close-outs read from `V81` and new risk and withdrawals from `V84`, the house loss trigger, and the indexes that find the accounts and orders a price affects |
| Toxicity | `markouts`, `toxicity/` | Markouts after each trade and the toxicity score built from them |
| Funds and access | `funds`, `financing/`, `deposits/`, `custody_indexes/`, `withdrawal`, `access/`, `auth`, `eip712`, `hybrid`, `session_keys`, `sub_accounts` | Deposits, the committed indexes of receipts that deposit instructions read and of the withdrawal queue that approvals read, overnight financing and the root over each account's charges, withdrawals and their queue, eligibility and screening, signed requests, the ML-DSA-65 half of the operator's signature, and session keys, and sub-accounts with the transfers between an owner's accounts and the volume tier, toxicity score and emissions they share with it |
| Operator and governance | `admin/`, `operator_bounds/`, `listing_bounds/`, `notice/`, `governance/`, `election`, `turns/`, `operator_faults`, `protocol/` | Operator instructions and the bounds on them, notices, votes, the elected operator, daily turns, fault penalties and protocol versions |
| MONKEY and house capital | `emissions`, `staking/`, `inputs`, `awards`, `carry/`, `notes/` | MONKEY emissions, the USDC distributions to stakers and the slashes that lower their stakes, the records of the events the staking contract and the registry count, the bug bounty awards each distribution pays first, the genesis that carries them from another log, and senior notes, outside capital lent to the house ahead of the stakers' equity |
| State tree | `merkle/`, `tracked`, `witness/`, `fixed/`, `bounds/` | The state tree in versions that a node can feed in parts, its proofs, change tracking for the root, a step's witness with the class of each kind of leaf it reads, fixed-point arithmetic, with `exp`, `ln` and the normal distribution at a wider scale, and the caps on every collection and string a listing, the parameters, a vote or a command carries, which keep each leaf's encoding bounded |

Each module's own documentation describes how it works. Protocol tests are in `tests/`, grouped
by area, with the shared harness in `tests/common/`. `tests/reference/` holds one reference log per
protocol version.

## Configuration

The crate reads no configuration, and the `sign_request` example reads the account's private key
from `SIGNER_KEY`. The crate has three features:

- `short-turns` makes an operator's turn five minutes long instead of a day, for development
  stacks. A log written under this feature replays only under it, and a production build of the
  trading server refuses it.
- `short-horizon` sets the dispute's horizon at 2^8 units instead of 2^32, for development stacks.
  A log written under this feature replays only under it, and a production build of the trading
  server refuses it.
- `closeout-oracle` adds test hooks that check the close-out index, the level index and the
  trigger index against a full scan. The crate's own tests turn it on.

## Testing

```shell
cargo test -p engine-core
```

This command runs the unit, protocol and property tests. CI also runs two of them on x86_64 and
aarch64 Linux, because they guard replay:

- `cargo test -p engine-core --test reference_logs` replays every log in `tests/reference/` and
  fails at the first sequence number whose state root differs from the committed one. It replays
  each log again unit by unit, each unit resumed from the continuation's encoding with every field
  the root leaves out dropped and rebuilt, to the same roots, events and entry digests.
  `scripts/check-reference-logs.sh` fails a branch that changes, renames or deletes one of them.
- `cargo test -p engine-core --test invariants` runs 1,024 generated sessions from a fixed seed and
  checks the accounting invariants after every command.

The latency benchmarks are ignored by default and need a quiet machine. `hot_path_benchmark`,
`launch_book_benchmark`, `mass_events_benchmark` and `portfolio_margin_benchmark` in `tests/` each
give their command and their budgets in their documentation. For example, the following command
times the engine's hot path:

```shell
cargo test -p engine-core --test hot_path_benchmark --locked -- --ignored --nocapture --test-threads=1
```

## Adding a protocol version

A change to the engine's state, to how the state is serialised, or to what a command does changes
the state roots that existing logs replay to. Such a change ships as a new protocol version, and the
reference log of every earlier version must still replay unchanged. A change to the events that a
command emits is also a protocol change, even when the state roots stay the same.
`engine-node`'s reference logs carry each command's events, and `engine replay` refuses a log whose
events differ from those the engine emits.

To add a version:

1. Add the version in code, following the steps in the documentation of
   [`src/protocol.rs`](src/protocol.rs).
2. Write the version's reference session as `examples/reference_log/v<N>.rs`. Declare it in
   `examples/reference_log/main.rs`, and call its `session` function at the end of
   `examples/reference_log/session.rs`, so that the session activates the new version and exercises
   its rules.
3. Write the version's reference log, where `<N>` is the new version's number. The generator
   refuses to overwrite an existing file.

   ```shell
   cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl
   ```

4. Write `engine-node`'s reference log from it, which adds the events each command emits:

   ```shell
   cargo run -p engine-node --example reference_log -- \
     crates/core/tests/reference/v<N>.jsonl crates/node/tests/reference/v<N>.jsonl
   ```

5. Commit both files. The replay tests and CI find them with no other change.

Every log starts under `V2`, so `v1.jsonl` and `v2.jsonl` both replay under it. A log whose genesis
carries another log's state (`carry`) has reference logs of its own, `v<N>-carried.jsonl`, whose
genesis carries the reference session's state under version `<N>`, for each version that changes
a carried log's rules. `reference_log` writes the newest one when given its path after the
first, and `engine-node`'s `reference_log` writes the node's from it, as in step 4.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

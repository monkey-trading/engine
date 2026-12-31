<!-- prose-check -->
# monkeytrading

monkeytrading is an engine for trading contracts for difference (CFDs). It is built to run inside a
confidential-computing enclave, and it publishes every instruction it processes.

- [Status](#status)
- [How it works](#how-it-works)
- [Getting it](#getting-it)
- [What you get](#what-you-get)
- [Running it](#running-it)
- [Talking to it](#talking-to-it)
- [Verifying it](#verifying-it)
- [Contributing](#contributing)
- [Security](#security)
- [License](#license)

A contract for difference lets you take a long or short position on a market's price without owning
the asset. On monkeytrading you trade crypto-assets, currencies, stock indices, commodities and US
shares against the house, which takes the other side of every trade. What sets monkeytrading apart
from a conventional broker is that the house's rules are the code in this repository.

The engine runs inside an enclave, a virtual machine whose memory the host machine can neither read
nor alter. The enclave's processor signs an attestation, a report that identifies the exact code the
enclave is running.

The trading server publishes every instruction it processes, together with its effects. At regular
intervals, the enclave signs a fingerprint of the entire state, known as a Merkle root. Each signed
fingerprint is called a checkpoint. Anyone can replay the published record, running its instructions
through the engine again, and confirm that the state they are shown is the one the rules produce.

Collateral is held as USDC in a vault contract on Arbitrum One. The vault pays the withdrawals that
the enclave approves. If the engine stops, the vault lets every account recover its funds.

## Status

monkeytrading has not launched and holds no real funds.

| Part | State |
| --- | --- |
| Engine and trading server | Runs end to end on a single machine |
| Crypto prices | Live from Coinbase and Kraken |
| FX, index, commodity and share prices | Tested against local stand-ins for Massive and Alpaca; the vendor accounts are not yet in place |
| Custody vault, MONKEY, staking and operator rotation | Tested on local Anvil chains, with test deployments on Arbitrum Sepolia and Ethereum Sepolia; no contract is deployed on a mainnet or holds real funds |
| Account screening | Tested against a synthetic source; the production source has not been chosen |
| Enclave | The image builds reproducibly, and boots and attests on an AMD EPYC 8224P test host with SEV-SNP, AMD's confidential-computing hardware. Key handovers and secret delivery have not yet run on that hardware |

At launch, one organisation controls every operator and runs the project's watchers. Its stake
decides price challenges, it decides parameter votes, and it holds the multisig that governs the
vault and acts as its guardian. The page
[Spreading trust beyond the launch operator](docs/spreading-trust.md) says what that means for a
trader, and describes the direction that the project intends to take.

## How it works

This section summarises the rules a trader meets, and [the trading rules](docs/trading-rules.md) set
out each of them in full, with the values the engine launches with. The
[security model](docs/security-model.md) states what each part of the system is trusted for.

### Prices and orders

Each market has a reference price, which the engine calculates from the quotes of independent
venues. The reference price is the median of the mid prices that the market's venues have quoted
within the last second. A venue's mid price is the midpoint between its best bid and its best offer.

A market can be traded only while at least its minimum number of venues have quoted within the last
second. Their quotes must also agree to within the market's divergence limit. Otherwise the market
has no price, and no order in it can be executed. The same is true while the market's exchange is
closed.

The three crypto markets, BTC-USD, ETH-USD and SOL-USD, require two venues. The other 31 markets
require one venue. Massive is the only source for the 4 foreign exchange, 4 index and 3 commodity
markets, and none of them has a price while Massive is unavailable. Alpaca is the only source for
the 20 US share markets, and none of them has a price while Alpaca is unavailable. The index and
commodity markets are priced from their front-month futures contracts.

A divergence limit compares a market's venues with each other. A market with one venue has nothing
to compare, so its divergence limit has no effect. The table lists those limits as the market's
configuration holds them.

The divergence limit is measured in basis points, abbreviated to bps. One basis point is one
hundredth of one percent.

| Markets | Venues | Trading hours | Divergence limit |
| --- | --- | --- | --- |
| BTC-USD, ETH-USD, SOL-USD | Coinbase, Kraken | Always open | 25 bps |
| EUR-USD, GBP-USD, USD-JPY, AUD-USD | Massive | Sunday 17:00 to Friday 17:00, New York time | 5 bps |
| US500, US100, US30, JP225, XAU-USD, XAG-USD, WTI | Massive | CME Globex sessions; JP225 follows Osaka Exchange | 10 bps |
| 20 US shares, from AAPL to ORCL | Alpaca | 09:30 to 16:00 New York time, excluding NYSE holidays | 10 bps |

Every order is executed against the house at the reference price, plus a spread for a buy or less a
spread for a sell. A market order is rejected if its execution price would be worse than the price
you were quoted by more than your maximum slippage. Your maximum slippage is the largest move of the
price against you that you accept on a market order.

A limit order is executed once its execution price reaches its limit. A stop order is executed once
the reference price reaches its stop. Two limit or stop orders can be
[linked](docs/trading-rules.md#linked-orders), so that when either is executed, the other is
cancelled.

You can attach a take profit and a stop loss to a position. Either closes the whole position when
the price at which the position would close, including the spread, reaches its level. A stop loss
may be executed at a worse price than its level if the market gaps. A stop loss can also trail the
price at a fixed distance.

### Costs

Every trade pays a spread, which is charged when you open a position and again when you close it.
The spread rises in bands as a position grows.

Your volume tier depends on the trading volume you have built up over the last 30 days, and every
new wallet starts at tier 0. A higher tier extends the band in which you pay the lowest spread, and
raises your maximum leverage.

On BTC-USD, for example, an account at volume tier 2 pays 2 bps on the first $2 million of a
position. The account pays 4 bps on the part up to $10 million, and 8 bps on any part above that.

No fee is charged on a losing trade. On a winning trade, a share of the realised profit is charged
as a fee, after the spreads paid on opening and closing. The fee falls the longer the position has
been held. It is 100% on a position closed within 10 seconds of opening, and 10% on one held for 15
minutes or more.

A position held through the daily rollover at 22:00 London time pays or receives a day's financing.
A long position pays a benchmark interest rate plus a markup, and a short position receives the
benchmark rate less the markup. Volume tiers 2 and 3 also reduce the fee on profit and the financing
markup.

A toxicity add-on of 2 or 5 bps widens the spread for accounts whose trades are consistently
followed by price moves in their favour. A market's stress level also widens its spreads in
turbulent conditions. Neither can raise the spread on closing a position above the market's closing
spread cap, which ranges from 17 bps on FX to 35 bps on ETH-USD and SOL-USD.

### Margin and close-out

Margin is the collateral that your open positions require. Your equity is your balance plus the
profit or loss on those positions. Margin is shared across all the positions in your account. Each
market sets its margin as a percentage of position value, rising in bands as the position grows.

On BTC-USD and ETH-USD, the margin on the first $2 million is 1%, which allows leverage of 100 times
at tier 0. Markets that move together, such as the US index futures, form offset groups. Within a
group, your long and short positions offset each other. The part of each side that the other side
matches receives a credit. The credit is never more than a set share of that part's margin, and the
part that offsets nothing keeps its full margin.

Your total margin after these credits is called the portfolio requirement.

When you open or add to a position, or make a withdrawal, your equity must meet the initial
requirement. The initial requirement is the portfolio requirement with your volume tier's discount
taken off each margin band. The discount is 5% at tier 1, 10% at tier 2 and 15% at tier 3. Each band
also stays at least the tier's margin floor, which is zero at launch.

The close-out level is half of the portfolio requirement, at each market's margin bands with no tier
discount. If your equity falls below that level, the engine closes one position or group at a time,
until your equity is back at the level or above. Any loss beyond your balance is borne by the house,
not by you.

[The trading rules](docs/trading-rules.md#margin-and-close-out) set out the order in which a
close-out closes positions, and how an order that closes one leg of a hedge is checked.

Margins do not change with the time of day or week. They do not rise before a weekend or holiday
closure, and no position is closed out because its market is about to close. When a market reopens
at a different price, the same close-out rule applies at the new price.

### Funds and MONKEY

Deposits and withdrawals are made in USDC through the vault. Before an account's first deposit is
credited or its first order is accepted, the account must sign an eligibility declaration.

Withdrawals join a public first-in, first-out queue. The vault pays each withdrawal once the enclave
has signed an authorisation for it. The authorisation carries a proof against a checkpoint that the
enclave posted to the vault.

The vault pays only once 60 minutes have passed since that checkpoint was posted. This period is the
checkpoint's challenge window. The vault's guardian is a multisig that can pause withdrawals and
retire the enclave's key. Within the challenge window, the guardian can stop a false checkpoint from
paying, as [the security model](docs/security-model.md#the-challenge-window-and-the-cap) describes.

Withdrawals against checkpoints younger than a day share a cap. The cap is a tenth of the vault's
USDC in any 24 hours. A withdrawal past the cap waits until its checkpoint is a day old.

A challenge can hold payments longer. Anyone who cannot get the instructions that a checkpoint
covers can challenge it. Payments against that checkpoint and every later one then wait until the
trading server publishes those instructions on chain. If it does not do so within the deadline, the
vault refuses the checkpoint and pauses payments until a later one is settled.

If the enclave stops posting checkpoints for 14 days, anyone can start the vault's exit. The exit
pays each account what it is owed in the latest settled checkpoint. A checkpoint is settled once its
challenge window has ended and no challenge holds it or an earlier checkpoint.

MONKEY is a token. Each account claims its MONKEY from the MONKEY minter contract, with a proof
against one of the vault's checkpoints. Every ten minutes, a fixed amount of MONKEY is distributed
among the traders who realised a loss in that period, in proportion to the size of their losses.

Staked MONKEY earns a daily share, paid in USDC, of the house's net asset value above a reserve of
$30.5 million. Bug bounty awards are paid first from each day's distribution, within a cap. An award
is paid only after a vote approves it, as the
[security model](docs/security-model.md#monkey-staking-and-distributions) describes.

The voters are the operators who take turns running the trading server. Each operator's vote is
weighted by the MONKEY that stakers have voted for that operator.

### Changes to the rules

The operator, who runs the trading server, lists markets, publishes benchmark interest rates and can
suspend new positions. No operator action can prevent you from reducing or closing a position in a
market that is open and has a price. Fees, spreads, margins and the other trading settings can
change only after seven days' public notice.

Each change to the rules takes effect as a new protocol version, so that an old log still replays
under the rules that applied when it was written. The
[version list](crates/core/src/protocol/versions.rs) describes each version.

## Getting it

You need Linux or macOS, with these tools:

- the latest stable Rust toolchain;
- Python 3.11 or later, for the tests;
- `curl`, and `jq` 1.6 or later, for the examples;
- Foundry 1.8.3, for the local-chain example;
- for the browser verifier: rustup with Rust 1.99.1 and its `wasm32-unknown-unknown` target,
  wasm-bindgen-cli 0.2.129, and Node.js 18 or later.

```shell
git clone https://github.com/monkey-trading/engine.git
cd engine
cargo build -p engine-node
```

These commands build the `engine` binary, from the `engine-node` crate, into `target/debug/engine`.
No release has been published yet. Commands, config keys and output call a running trading server a
node.

## What you get

| Part | Purpose |
| --- | --- |
| `engine run` | Runs the trading server, which processes instructions, writes and publishes the log, signs checkpoints and serves the API. Example: `engine run --config config/dev.toml` |
| `engine replay` | Replays a published log and checks the state fingerprint and signature at every checkpoint. Example: `engine replay --log data/dev/log` |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. Example: `engine verify-attestation --attestation attestation.json --release release.toml --processor Genoa` |
| `engine verify-response`, `engine verify-frames` | Check a signed API response, or a signed stream connection, against the attested key. [A signed answer](docs/verifying.md#a-signed-answer) shows `verify-response` |
| `engine exit-proof` | Builds, from a published log, the proofs an account needs to recover its funds through the vault's exit. Example: `engine exit-proof --log data/dev/log --seq <seq> --account <address>`, where `<seq>` is the exit's checkpoint, which [the log archive runbook](ops/runbooks/log-archive.md#read-the-log-from-the-bucket-alone) shows how to read, and `<address>` is the account's address |
| `engine carry` | Writes a carry file from a checkpoint of a published log, for a move to a new vault. The new vault's first log starts from that file. The file holds each account's MONKEY entitlement, the emission schedule, the total staked and the last block of staking events that the old log recorded. It also holds every bug bounty award at its whole amount, whatever the old log has already paid. It carries no balance, position or distribution. Example: `engine carry --log data/dev/log --out carry.json` |
| `engine flow-report` | Writes a static JSON report, from a published log, of the trades in the markets that a research piece covers. The report compares the trades made after the piece was published with those made before it, as a baseline. A trade's markout is the move of the reference price in the trade's favour, in basis points. The report gives each trade's markout 5 seconds, 1 hour and 1 day after the trade. Example: `engine flow-report --log data/dev/log --published <time> --leg BTC-USD:buy`, where `<time>` is the publication time as an RFC 3339 time or in Unix milliseconds |
| `engine watch` | Follows the operator's log through its archive and signed stream, and replays it. It raises a Critical alert when a checkpoint, or a digest of the log that the server posts on chain, does not match the replay. When it holds two signed records from one signing key that cannot both be true, it can submit them on chain as a proof. Example: `engine watch --config config/watch.toml --allow-mock` |
| `engine vote` | Votes a MONKEY staker's stake in price challenges, from the watcher's copy of the log and each venue's published history. It runs beside `engine watch`. Example: `engine vote --config watch.toml`, where `watch.toml` is a watcher's config with a `[vote]` section, as [Running a watcher](ops/runbooks/watcher.md#price-challenges) shows |
| `engine admin`, `engine ct-watch` | The operator's tools, which sign administrative instructions and watch Certificate Transparency logs for a certificate that no attestation names |
| [`contracts`](contracts/README.md) | The vault, the MONKEY token, staking and the operator registry, as a Foundry project |
| [`crates/core`](crates/core/README.md) | The engine itself, a deterministic state machine that enforces the trading rules |
| [`crates/verify-wasm`](crates/verify-wasm/README.md) | The browser verifier, published as an npm package. It is the same Rust code that `engine verify-attestation`, `engine verify-response` and `engine verify-frames` run, built to WebAssembly for a web page. Its README shows how to build it, check it against the command-line tools, and call it |
| [`image`](image/README.md) | The reproducible SEV-SNP enclave image |

## Running it

### A local server with simulated prices

To try the engine on your own machine, with simulated prices and no external service other than a
time source, run:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

This command:

- serves the API over TLS at `https://127.0.0.1:8080`, which `node.listen` sets, with a self-signed
  certificate;
- serves Prometheus metrics at `http://127.0.0.1:9464/metrics`, which `metrics.listen` sets;
- simulates the enclave, custody and the price feeds, with three simulated venues quoting eight
  markets (BTC-USD, ETH-USD, EUR-USD, US500, DE40, XAU-USD, WTI and AAPL);
- lists a bull and a bear [knock-out](docs/trading-rules.md#knock-outs) market on BTC-USD. A
  knock-out follows its market's price, and closes at a level that you choose;
- writes the log to `data/dev/log`, which `node.log_dir` sets, and the account history to
  `data/dev/history`, which `history.dir` sets;
- processes nothing until two of three public Roughtime servers, which give a signed time, agree on
  the time.

The server is running once its terminal output shows
`first trusted time sample: sequencing started`. In another terminal, the following command lists
each market, whether it currently has a price, and its last reference price, which the API calls
`mark`:

```shell
curl -sk https://127.0.0.1:8080/v1/markets | jq -r '.[] | [.symbol, .pricing.priced, .mark] | @tsv'
```

AAPL shows `false` outside New York Stock Exchange hours. This server does not accept deposits or
orders, because both require a screening source that `config/dev.toml` does not configure. Press
Ctrl-C to stop the server.

**The genesis is the set of markets and settings with which a log starts. The config's `[genesis]`
section names it. A server refuses to start on a log whose genesis differs from its config. If you
edit that section, remove `data/dev` before you start the server again. Removing it deletes the
local log and history.**

### With live crypto prices

To price BTC-USD and ETH-USD from Coinbase and Kraken, create a copy of the configuration that uses
live venues, and start the server with it:

```shell
mkdir -p data
sed '/^\[feeds\]/,/^\[/ s/^provider = "mock"/provider = "venues"/' config/dev.toml >data/venues.toml
cargo run -p engine-node -- run --config data/venues.toml
```

The server connects to both venues' public feeds without an API key. Once the server is running, the
`curl` command above shows `true` for BTC-USD, ETH-USD and the two BTC-USD knock-out markets. It
shows `false` for the other six markets.

### Against a local chain with the vault

To deposit USDC into the vault, have the deposit credited and trade with signed orders, install the
contracts' dependencies and run the funding and trading scenario:

```shell
(cd contracts && forge soldeer install)
./scripts/dev-access-enforcement.sh
```

The scenario starts Anvil, a local Ethereum chain, on port 8545, with a mock USDC token and the
vault. It starts a synthetic screening source on port 18846, three RPC proxies on ports 18545 to
18547, and a server using [`config/anvil.toml`](config/anvil.toml) with its API on port 8080.

The scenario then deposits funds, places signed orders, restarts the server and replays the log. All
of its data is kept in a temporary directory. To use other ports, set `ANVIL_PORT`, `API_PORT`,
`METRICS_PORT` and `ACCESS_SOURCE_PORT`. The scenario has succeeded when its last line reads
`PASS: every deposit credited or held once after finality; public log replay verifies`.

## Talking to it

The server provides a REST API under `/v1` and a WebSocket stream at `/v1/stream`, both over TLS on
the address that `node.listen` sets. A request that acts for an account, such as an order or a
withdrawal, must carry the account's EIP-712 signature, a wallet signature over structured data. It
must also carry the account's next nonce and an expiry no more than five minutes ahead. The nonce is
a counter, so the engine accepts each signed request only once.

When a request carries an `X-Engine-Challenge` header of 32 random bytes in hexadecimal, the enclave
signs the answer together with the request and the challenge. The [API reference](docs/api.md) lists
every endpoint and request body.

## Verifying it

Anyone can check the trading server without trusting whoever runs it.
[Verifying the trading server](docs/verifying.md) gives each check in full, with its commands and
their output.

- **The log.** Replay applies every instruction in a log with this repository's code, and checks the
  state fingerprint and signature at each checkpoint. If a server reports a state that its own log
  does not produce, replay exposes the difference.
- **The archive.** A running server publishes its log's archive, so the whole log can be replayed
  from the server's URL.
- **The vault's checkpoints.** A log head is the sequence number of the server's newest instruction
  and a digest of the log up to it, which the server signs and posts on chain. `engine watch`
  replays the operator's log as it is published, and raises a Critical alert when a checkpoint or
  log head posted on chain does not match the replay. [Run a watcher](docs/watching.md) shows how to
  start one from the watcher image that each release publishes.
- **The enclave.** `engine verify-attestation` checks which code holds the signing key.
- **A signed answer.** The enclave signs each answer twice, with ECDSA and with the post-quantum
  ML-DSA-65, over the request, its challenge and the answer. `engine verify-response` checks both
  signatures.

This command replays the local server's log:

```shell
cargo run -p engine-node -- replay --log data/dev/log
```

Replay prints `verified: <n> commands, <n> checkpoints, final root 0x…`, followed by the keys that
signed the checkpoints. The log calls each recorded instruction a command.

**A signature cannot prevent someone between you and the server from delaying an answer, or from
sending your request to the server first. Before you treat an order or withdrawal as rejected,
request your account from `GET /v1/accounts/{address}` with a new challenge, and confirm the
rejection from the server's signed answer.**

## Contributing

Pull requests against `main` are welcome. For a large change, please open an issue first. CI runs
the checks that the changed files affect, and a maintainer approves each pull request before it
merges.

- Format Rust code with `cargo fmt`, and keep
  `cargo clippy --workspace --all-targets -- -D warnings` free of warnings. Test the crates you
  change, and keep each Rust file within 500 code lines. Comment lines do not count.
- `engine-core` must stay deterministic. A change to its rules, state or events ships as a new
  protocol version, as [Adding a protocol version](crates/core/README.md#adding-a-protocol-version)
  describes.
- Commit and pull request titles take the form `[<scopes>] Subject`, for example
  `[core,node] Cap the spread charged on closing a position`.

## Security

Please report vulnerabilities privately, through GitHub's private vulnerability reporting or by
email to william.jevons@proton.me, and never in a public issue. [SECURITY.md](SECURITY.md) describes
the scope, what a report should include and how quickly to expect a response.

## License

monkeytrading, including its contracts, is licensed under the Apache License 2.0. The licence text
is in [`LICENSE`](LICENSE).

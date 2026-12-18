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
| Custody vault, MONKEY, staking and operator rotation | Tested on local Anvil chains; no contract has been deployed |
| Account screening | Tested against a synthetic source; the production source has not been chosen |
| Enclave | The SEV-SNP image builds reproducibly, boots on an AMD EPYC 8224P test host and attests there; key handovers and secret delivery have not yet run on SEV-SNP hardware |

## How it works

This section summarises the rules a trader meets, and [the trading rules](docs/trading-rules.md) set
out each of them in full, with the values the engine launches with. The
[security model](docs/security-model.md) states what each part of the system is trusted for.

### Prices and orders

Each market has a reference price, which the engine calculates from the quotes of independent
venues. The reference price is the median of the mid prices that the market's venues have quoted
within the last second. A venue's mid price is the midpoint between its best bid and its best offer.

A market can be traded only while at least its minimum number of venues have quoted within that
second. Their quotes must also agree to within the market's divergence limit. Otherwise the market
has no price, and no order in it can be executed. The same is true while the market's exchange is
closed.

Every market requires two venues, except the index and commodity markets. These are priced from
their front-month futures contracts, and Massive is their only source. They have no price while
Massive is unavailable. The divergence limit is measured in basis points, abbreviated to bps. One
basis point is one hundredth of one percent.

| Markets | Venues | Trading hours | Divergence limit |
| --- | --- | --- | --- |
| BTC-USD, ETH-USD, SOL-USD | Coinbase, Kraken | Always open | 25 bps |
| EUR-USD, GBP-USD, USD-JPY, AUD-USD | Massive | Sunday 17:00 to Friday 17:00, New York time | 5 bps |
| US500, US100, US30, JP225, XAU-USD, XAG-USD, WTI | Massive | CME Globex sessions; JP225 follows Osaka Exchange | 10 bps |
| 20 US shares, from AAPL to ORCL | Massive, Alpaca | 09:30 to 16:00 New York time, excluding NYSE holidays | 10 bps |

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
may be executed at a worse price than its level if the market gaps, and it can also trail the price
at a fixed distance.

### Costs

Your volume tier depends on the trading volume you have built up over the last 30 days, and every
new wallet starts at tier 0. A higher tier extends the band in which you pay the lowest spread, and
raises your maximum leverage. Tiers 2 and 3 also reduce the profit fee and the financing markup.

Every trade pays a spread, which is charged when you open a position and again when you close it.
The spread rises in bands as a position grows. On BTC-USD, for example, an account at volume tier 2
pays 2 bps on the first $2 million of a position. The account pays 4 bps on the part up to $10
million, and 8 bps on any part above that.

No fee is charged on a losing trade. On a winning trade, a share of the realised profit is charged
as a fee, after the spreads paid on opening and closing. The fee falls the longer the position has
been held. It is 100% on a position closed within 10 seconds of opening, and 10% on one held for 15
minutes or more.

A position held through the daily rollover at 22:00 London time pays or receives a day's financing.
A long position pays a benchmark interest rate plus a markup, and a short position receives the
benchmark rate less the markup.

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
group, the part of your long positions that your short positions offset, and the reverse, receives
a credit. The credit is never more than a set share of that part's margin, and the part that offsets
nothing keeps its full margin.

Your total margin after these credits is called the portfolio requirement. The close-out level is
half of it, at each market's own margin bands. If your equity falls below that level, the engine
closes one position or group at a time, until your equity is back at the level or above. Any loss
beyond your balance is borne by the house, not by you.

[The trading rules](docs/trading-rules.md#margin-and-close-out) set out the order in which a
close-out closes positions, and how an order that closes one leg of a hedge is checked.

When you open or add to a position, or make a withdrawal, your equity must meet the portfolio
requirement at the initial margin bands. There, a higher volume tier takes a share off each band: 5%
at tier 1, 10% at tier 2 and 15% at tier 3. Each band also stays at least the tier's margin floor,
which is zero at launch.

Margins do not change with the time of day or week. They do not rise before a weekend or holiday
closure, and no position is closed out because its market is about to close. When a market reopens
at a different price, the same close-out rule applies at the new price.

### Funds and MONKEY

Deposits and withdrawals are made in USDC through the vault. Before an account's first deposit is
credited or its first order is accepted, the account must sign an eligibility declaration.

Withdrawals join a public first-in, first-out queue. The vault pays each withdrawal once the enclave
has signed an authorisation for it. The authorisation carries a proof against a checkpoint that the
enclave posted to the vault. Anyone may dispute that checkpoint for 60 minutes after its posting,
its challenge window, and the vault pays only after that window.

Withdrawals against checkpoints younger than a day share a cap, a tenth of the vault's USDC in any
24 hours. A withdrawal past the cap waits until its checkpoint is a day old.

If the enclave stops posting checkpoints for 14 days, anyone can start the vault's exit. The exit
pays each account what it is owed in the latest checkpoint whose challenge window has ended.

MONKEY is a token minted against the vault's checkpoints. Every ten minutes, a fixed amount of
MONKEY is distributed among the traders who realised a loss in that period, in proportion to the
size of their losses.

Staked MONKEY earns a daily share, paid in USDC, of the house's net asset value above a reserve of
$30.5 million. Bug bounty awards that a vote approves are paid first from each day's distribution,
within a cap, as the [security model](docs/security-model.md#monkey-staking-and-distributions)
describes.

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
- `curl` and `jq`, for the examples;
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
| `engine verify-response`, `engine verify-frames` | Check a signed API response, or a signed stream connection, against the attested key. [A signed answer](#a-signed-answer) shows `verify-response` |
| `engine exit-proof` | Builds, from a published log, the proofs an account needs to recover its funds through the vault's exit. `<seq>` is the exit's checkpoint, which [the log archive runbook](ops/runbooks/log-archive.md#read-the-log-from-the-bucket-alone) shows how to read. Example: `engine exit-proof --log data/dev/log --seq <seq> --account <address>` |
| `engine carry` | Writes the carry file for a move to a new vault, from a published log's checkpoint. The file holds each account's MONKEY entitlement, the emission schedule, the staking records' frontier and total, and every bug bounty award, unpaid. The new vault's first log starts from it. It carries no balance, position or distribution. Example: `engine carry --log data/dev/log --out carry.json` |
| `engine flow-report` | Writes a static JSON report, from a published log, of the trades in the markets that a research piece covers, after its publication and before it. For each trade, it gives the markout, the move of the reference price in the trade's favour in basis points. It gives it 5 seconds, 1 hour and 1 day after the trade. Example: `engine flow-report --log data/dev/log --published <time> --leg BTC-USD:buy` |
| `engine watch` | Follows the operator's log through its archive and signed stream, and replays it. It raises an alert when a checkpoint or a log head that is posted on chain does not match the replay. Example: `engine watch --config config/watch.toml --allow-mock` |
| `engine admin`, `engine ct-watch` | The operator's tools, which sign administrative instructions and watch Certificate Transparency logs for a certificate that no attestation names |
| [`contracts`](contracts/README.md) | The vault, the MONKEY token, staking and the operator registry, as a Foundry project |
| [`crates/core`](crates/core/README.md) | The engine itself, a deterministic state machine that enforces the trading rules |
| [`crates/verify-wasm`](crates/verify-wasm/README.md) | The browser verifier, a WebAssembly build of the same checks that a web page calls, published as an npm package. Its README shows how to build it, check it against the command-line tools, and call it |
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

**The genesis is the set of markets and settings with which a log starts, which the config's
`[genesis]` section names. A server refuses to start on a log whose genesis differs from its config.
If you edit that section, remove `data/dev` before you start the server again. Removing it deletes
the local log and history.**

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

### The log

Replay applies every instruction in a log with this repository's code, and checks the
state fingerprint and signature at each checkpoint. If a server reports a state that its own log
does not produce, replay exposes the difference.

```shell
cargo run -p engine-node -- replay --log data/dev/log
```

Replay prints `verified: <n> commands, <n> checkpoints, final root 0x…`, followed by the keys that
signed the checkpoints. With `--attestation`, replay also requires every checkpoint to be signed by
a key that a verified attestation names.

### The archive

A running server publishes its log's archive, so the whole log can be replayed from
the server's URL. The log is stored in segments, files of consecutive instructions that a manifest
lists. Replay checks each segment against its manifest line before it replays the log. It downloads
each segment from the server, or from the public storage bucket that keeps the older ones, as
[the log archive runbook](ops/runbooks/log-archive.md#how-the-archive-works) describes:

```shell
cargo run -p engine-node -- replay --log https://<server>
```

`<server>` is the server's public hostname. Its TLS certificate must be issued by a public
certificate authority, as it is on a server configured with `[api.tls.acme]`. The download goes to
the system's temporary directory, which `TMPDIR` sets, and needs room for the whole log.
`engine exit-proof --log` and `engine carry --log` take the same URL.

The bucket alone holds the log up to the vault's latest checkpoint. You can therefore replay the log
and build exit proofs with no server running, using the commands in
[Read the log from the bucket alone](ops/runbooks/log-archive.md#read-the-log-from-the-bucket-alone).

### The vault's checkpoints

A checkpoint is only as good as the log behind it. Anyone can run
`engine watch`, outside any enclave and with no key, to replay the operator's log as it is
published. It raises the Critical alert `watch_root_mismatch` when a checkpoint that the vault
accepted does not match the replay.

A log head is the sequence number of the server's newest instruction and a running digest of every
instruction up to it, which the server signs and posts on chain. The watcher also compares each log
head that the `LogHeads` contract holds with the replay, and raises an alert of its own when one
does not match. The watcher sends no transaction, and it does not yet start a challenge. To run a
watcher, use this command:

```shell
cargo run -p engine-node -- watch --config <config>
```

`<config>` names the chain, the vault, three or more RPC providers and the operators to follow.
[config/watch.toml](config/watch.toml) is a config for a local chain, which the watcher reads only
with `--allow-mock`. [Running a watcher](ops/runbooks/watcher.md) says what a watcher costs and
needs.

### The enclave

The attestation shows which code holds the signing key.

```shell
curl -sk https://127.0.0.1:8080/v1/attestation > attestation.json
cargo run -p engine-node -- verify-attestation --attestation attestation.json \
  --release release.toml --processor Genoa
```

`release.toml` is the manifest that each [release](image/README.md#release) publishes. `--processor`
names the product under which AMD's key distribution service issues the host's certificates. It is
`Milan`, or `Genoa` for a Genoa, Bergamo or Siena host.

The launch measurement is the hash of the image that the processor started. The check passes only
when AMD's certificate chain signed the report, and the report meets every condition that
[the image's README](image/README.md#attestation) lists.

Among those conditions, the launch measurement must match the release's image. The report must also
bind the signing key, the id of the enclave's ML-DSA-65 key, and a configuration that the release
lists. Anyone can [rebuild the image](image/README.md) to confirm its measurement. Against the local
server, which simulates its enclave, the command prints
`the quote is not an SEV-SNP attestation report; a mock quote never verifies`.

### A signed answer

Each answer carries two signatures, an ECDSA signature and a post-quantum
ML-DSA-65 signature, and verifies only with both. The local server runs on chain 31337 with the zero
vault address. The following commands send a request with a fresh challenge and verify the answer
against the address and the ML-DSA-65 key that the attestation names:

```shell
API=https://127.0.0.1:8080
CHALLENGE=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
curl -sk -D headers -o body -H "X-Engine-Challenge: $CHALLENGE" $API/v1/markets
cargo run -p engine-node -- verify-response \
  --signer "$(jq -r .enclave_address attestation.json)" --attestation attestation.json \
  --chain-id 31337 --vault 0x0000000000000000000000000000000000000000 \
  --challenge $CHALLENGE --path /v1/markets --headers headers --body body
```

The final command prints
`verified: status 200, signed by 0x… and ML-DSA key 0x… at <time> ms, log head seq <seq>`. The time
is the server's clock when it answered, in milliseconds since the Unix epoch. The last number is the
sequence number of the latest instruction the server had recorded in its log.

[Verifying an answer](docs/api.md#verifying-an-answer) gives the error for an answer whose body has
changed. Against a live server, take the `--signer` address and the ML-DSA-65 key from an
attestation that you have verified with `engine verify-attestation`, never from the server's answer.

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
  change, and keep each Rust file within 500 lines.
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

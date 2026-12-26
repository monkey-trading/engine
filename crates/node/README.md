<!-- prose-check -->
# engine-node

The `engine` binary, which runs the trading engine inside the enclave, publishes its log and serves
the API.

`engine-node` builds the `engine` binary. Run as a server, it puts every incoming command in order,
writes the command to a public, append-only log, and then applies it to `engine-core`. A command's
effect reaches no client until the command is synced to disk.

The server signs checkpoints of the state root with a key that only its enclave holds. It serves the
REST API and the WebSocket stream, reads deposits from the custody vault, and takes prices from the
venues' feeds.

The host machine controls the enclave's clock, disk and network, so the server trusts none of them
without a check. It takes its time from signed Roughtime readings. It rejects a log that does not
match the checkpoints that the vault holds, and it terminates TLS inside the enclave. The same
binary also replays a published log, verifies attestations and signed answers, and provides the
operator's signing tools.

## Usage

| Command | Purpose |
| --- | --- |
| `engine run` | Runs the trading server. Its options are listed below the table. |
| `engine replay` | Replays a published log, and checks every state root and checkpoint signature. [Replaying a log](#replaying-a-log) describes its options. |
| `engine carry` | Builds the carry file from a published log's checkpoint, and prints what it carries. A new log's genesis takes from the file each account's MONKEY entitlement and every bug bounty award. The file also holds the source's total staked, which the new log mirrors again from the staking contract. The command takes the log as a directory or as a trading server's URL, and takes `--archive-config` as `engine replay` does. |
| `engine flow-report` | Writes a static JSON report from a published log about a research piece's legs. [The flow report](#the-flow-report) describes it. |
| `engine exit-proof` | Builds, from a published log alone, the proofs and vault calls with which an account recovers its funds through the vault's exit. The log can be a directory, a trading server's URL, or the archive's bucket alone. The bucket is read through the exit's checkpoint, which `--seq` and `--state-root` name. They are the vault's `exitSeq` and `exitRoot`, or, before the exit starts, the checkpoint store's `latestPastWindow()`. |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. |
| `engine verify-response`, `engine verify-frames` | Check a saved signed answer, or a saved signed stream connection and its chain points, against the attested address and ML-DSA-65 key. |
| `engine admin` | The operator's client. It signs administrative instructions with the operator's key, and submits them over TLS pinned to the attested key. It also delivers secrets into the enclave. |
| `engine ct-watch` | Watches Certificate Transparency logs for a certificate for the API's domain whose key no verified attestation names. It runs outside the enclave. |
| `engine watch` | Follows the operator's log into its own copy, and replays it. It raises an alert when a checkpoint that the vault accepted, or a head that `LogHeads` holds, does not match the replay. It runs outside the enclave and holds no key. |

`engine run` takes these options:

- `--new-key` seals new keys for a release that has none.
- `--predecessor <host:port>` takes the keys from the running release, once the vault makes this
  release current.
- `--standby` follows the current operator as a standby copy.
- `--frozen` rejects every client request. It serves a log's last starts before a new log carries
  its state, and the new log's starts before its public opening.

`engine <command> --help` lists each command's options.

To run a local server with a simulated enclave, custody and prices, run the following from the
repository root:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

The server serves the API at `https://127.0.0.1:8080` with a self-signed certificate, and metrics at
`http://127.0.0.1:9464/metrics`. It writes the log to `data/dev/log`. `node.listen`,
`metrics.listen` and `node.log_dir` in the configuration file change these. Configuration keys and
commands call a running trading server a node.

The server processes nothing until two of three public Roughtime servers agree on the time. It then
logs `first trusted time sample: sequencing started`. The
[root README](../../README.md#running-it) walks through this case and the others.

The metrics include three latency histograms that an operator watches under load:

- `engine_price_to_stamp_seconds`, the time that a venue quote waits from its receipt to its stamp;
- `engine_api_request_seconds`, the time from the API admitting a signed request to its reply;
- `engine_stream_lag_seconds`, the time from a command's stamp to its send to each stream
  subscriber.

The counter `engine_sequencer_busy_seconds_total` grows by the time that the sequencer's thread
spends working, so its rate is the share of the time that the thread is busy. The Grafana dashboard
in [`ops/grafana/`](../../ops/grafana/) shows all four.

The server provides a REST API under `/v1` and a WebSocket stream at `/v1/stream`. The
[API reference](../../docs/api.md) lists every endpoint, request body and answer. It also describes
how requests are signed, and how a client verifies the server's signed answers.

### Replaying a log

`engine replay` takes a log in any of these forms:

- a log directory, a downloaded archive or a single log file;
- the archive at a trading server's URL, which it downloads through the server and the bucket that
  the server redirects to;
- a log's place in the archive's bucket, which it reads from the bucket alone, through the vault's
  checkpoint that `--seq` and `--state-root` name.

It checks every instruction's chained digest and every seal's form. It checks in full the first and
last seal of each run of one signing key's seals. The last seal authenticates every instruction in
the run. The line after the checkpoint signers says how far the seals cover the log.

Its options are these:

- `--attestation` also requires every checkpoint signer to be a verified enclave. It holds each
  signer to the ML-DSA seals that its attestation's key requires.
- `--signer` pins one signer, and `--pq-key` names that signer's ML-DSA key file.
- `--every-seal` checks every seal in full, on one thread per core, or on the number of threads that
  `--replay-workers` names.
- `--snapshots <dir>` replays a log directory in ranges, several at once, from a directory of daily
  snapshots. A trading server with `[daily_snapshots]` serves them at `/v1/archive/snapshots/`.
- `--snapshots` also takes the server's URL. The replay then downloads each listed snapshot through
  the server and the bucket that the server redirects to.
- `--carry-source <log>` also checks a log whose genesis carried another log's state against that
  log's signed checkpoint.
- `--archive-config <node config>` first puts back into a log directory the segments that a node's
  local window removed. It takes them from the bucket that the configuration's `[archive]` names.
  `--carry-source-archive-config` does the same for the carry source.
- `--micro-steps` then runs every command again unit by unit, as a replay dispute dissects it. It
  prints each command's units and the most entries that one of its units read.
- `--witness`, beside `--micro-steps`, runs each unit again from a pruned witness. It does so for
  the protocol versions that commit what a witness needs, which the
  [version list](../core/src/protocol/versions.rs) names.

With `--snapshots`, each snapshot is checked against its checkpoint's signed root. With
`--custody-config` too, each snapshot's hybrid signature is checked against the vault's signer
epochs. Each range holds its seals to the keys that these options name, and checks them as the
options say. With `--every-seal`, each range uses `--replay-workers` threads of its own.

With `--micro-steps`, each unit must reach the events that the log holds, the entry's digest in the
command prefix and each checkpoint's root.

With `--witness`, the witness holds the part of the state that a unit reads, for the accounts that
an honest side of a dispute lists. It is padded with accounts that do not change the result. Each
unit run from it must reach the state root and continuation that the whole replay reaches. The
activation of those versions, and units that change custody state, are rejected.

### The flow report

`engine flow-report` writes a static JSON report of the fills that a research piece's legs drew from
its publication on. Each leg is a market and a fill side. The report sets them against the same
legs' fills in the window before publication. It names no account.

The report marks each fill against the index at 5 seconds, 1 hour and 1 day, as the toxicity score
marks fills. It clamps each markout to 1,000 basis points either way, as the score does. A fill with
no markout says why:

- the market could not deal at the horizon;
- the log ends before the horizon;
- for a fill before publication, the horizon ends after the piece was published, or a command at or
  after publication settles it. Such a fill is left out of the baseline's means.

The command takes the log as `engine carry` does. `--published`, `--leg MARKET:DIRECTION` and
`--window-hours` set the piece. A leg's market is its id, or the symbol that it had when the piece
was published. The command applies the log's commands, but does not check its signatures or roots,
which `engine replay` does.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| Startup | `node/`, `config/`, `telemetry`, `sequencer_thread` | Loading and checking the configuration, starting each part of the server in order, and the sequencer's dedicated thread |
| Sequencing and the log | `sequencer/`, `root_worker/`, `log/`, `archive/`, `snapshot/`, `daily_snapshots/`, `authenticated/`, `replay_audit/` | Putting commands in order and applying them, the state root's worker thread, the segmented public log with its ML-DSA seals and journal MACs, the log's archive in object storage, recovery, snapshots, the daily snapshots and their archive, and replay |
| API | `api/`, `tls/`, `limits/`, `access/`, `withdrawals/` | The REST API and stream, TLS with a certificate from an ACME authority, rate limits, account screening and withdrawal authorisations |
| Reads | `history/`, `stats/`, `status`, `flow_report/` | The account history index, the price history cache, the dashboard statistics, the operating status, and the flow report that measures a research piece's fills |
| Enclave and time | `tee/`, `secrets/`, `handover/`, `clock`, `trusted_time/`, `roughtime/`, `verify/` | Attestation, sealed keys, delivered secrets, handing the keys to the next release, trusted time and attestation checks |
| Custody and the chain | `custody/`, `checkpoints/`, `log_heads/`, `log_check/`, `exit/`, `carry/`, `seed_relay/` | Deposits and the RPC quorum, checkpoint posting and reconciliation, on-chain log heads, the log check before withdrawals, exit proofs, the carried genesis at a move to a new vault, and the turn-seed relayer |
| Operator rotation | `standby/`, `standby_key/`, `liveness/` | Following the current operator, standby keys, the liveness rule that promotes a standby, and fixing the fallback seed of a turn that no relay seeded |
| Prices | `feeds/`, `benchmarks/` | Venue and market-data feeds, and the fetches behind dated benchmark rates |
| Operations | `metrics/`, `monitor/`, `storage/`, `alerts/`, `episodes`, `throttle`, `admin/`, `ct_watch/`, `watch/` | Prometheus metrics, self-monitoring, disk alerts, alert routing, `engine admin`, `engine ct-watch` and `engine watch` |

Each module's own documentation describes how it works. The
[runbooks](../../ops/runbooks/README.md) hold the operator's procedures, and
[`ops/runbooks/alerts.md`](../../ops/runbooks/alerts.md) lists every alert that the server raises.

## Configuration

The server reads one TOML file, named by `--config` or `CONFIG_PATH`, with `config/dev.toml` as the
default. Every section rejects keys that it does not know.

| Sections | What they configure |
| --- | --- |
| `[node]`, `[logging]` | The API's address, the log directory and segment size, the checkpoint interval, client authentication, the threads that check instruction seals in a replay, and the log level |
| `[api]` | Connection and request limits, timeouts, browser origins, the PROXY protocol and the ACME certificate |
| `[tee]`, `[operator]` | Attestation, the CPU models that a peer enclave's quote may come from, key sealing, the handover and secrets listeners, and the operator's public key |
| `[custody]`, `[checkpoints]`, `[log_heads]` | The vault, its RPC providers, the operator registry's contracts, checkpoint posting and log head posting |
| `[liveness]`, `[seed_relay]`, `[standby]` | A rotation member's liveness caller, the turn-seed relayer and standby mode |
| `[feeds]`, `[time]`, `[benchmarks]`, `[access]` | Price feeds, Roughtime servers, benchmark publishers and the screening source |
| `[history]`, `[stats]`, `[snapshots]`, `[daily_snapshots]` | The history index and price history cache, dashboard retention, recovery snapshots, and the daily snapshots and how long the host keeps them |
| `[archive]` | The bucket that keeps the log's archive and every daily snapshot, and the window of the log that the host keeps |
| `[metrics]`, `[alerts]` | The metrics listener, alert routing to webhooks, and the disk alerts' thresholds (`[alerts.storage]`) |
| `[genesis]` | The parameters and markets that a new log's first start sequences, including portfolio margin's offset groups among the parameters |
| `[genesis.carry]`, `[genesis.notes]` | The log whose MONKEY and awards the genesis carries and whose stakes it mirrors again, and the senior notes' starting terms |

[`config/dev.toml`](../../config/dev.toml) runs everything against local simulations.
[`config/anvil.toml`](../../config/anvil.toml) runs custody against the vault on a local Anvil
chain.

A production configuration is a deployment's node sections, which start from
[`ops/runbooks/production-node.toml`](../../ops/runbooks/production-node.toml). They are followed by
[`config/benchmark-publishers.toml`](../../config/benchmark-publishers.toml) and
[`config/production-genesis.toml`](../../config/production-genesis.toml).

A release ships one such configuration for production and one for each of staging's three
operators, from [`config/release/`](../../config/release).

The `[genesis]` section is part of the protocol. A log records the genesis that it started with, and
the server rejects a log whose genesis differs from the configuration's. If you change `[genesis]`,
start with an empty log directory.

`engine admin` signs with the operator's key in one of these ways:

- from a Ledger, with `--ledger`;
- from `--key-file`, from the file that `OPERATOR_KEY_FILE` names, or from `OPERATOR_KEY`.

When the configuration names `operator.pq_public_key`, `engine admin` also signs with the operator's
ML-DSA-65 key. It reads that key from the passphrase-encrypted file that `--pq-key-file` or
`OPERATOR_PQ_KEY_FILE` names, which `engine admin pq-keygen` writes.

In a development build, some values may come from the environment variables that the configuration
names. These are a webhook URL (`url_env`), a vendor's API key (`api_key_env`), and Alpaca's key ID
and secret key (`key_pair`'s `key_id_env` and `secret_key_env`). A production build rejects these
variables, and takes those values only as secrets delivered into the enclave. The one exception is a
standby, which runs outside any enclave.

The crate has three features:

- `production` rejects a simulated enclave, custody or price feed, and an API without an ACME
  certificate. It also rejects a genesis market that fewer venues quote than it requires, and a
  secret read from the environment. The release image is built with this feature.
- `short-turns` makes an operator's turn five minutes long for development stacks. A `production`
  build does not compile with it.
- `ledger` lets `engine admin` sign on a Ledger over USB, which on Linux needs libudev. The release
  image is built without it.

## Testing

```shell
cargo test -p engine-node
cargo test -p engine-node --features production --lib production_build
```

The first command runs the unit tests and the integration tests in `tests/`. The integration tests
replay the crate's reference logs and check the production configuration templates. Two of those
test files run Python scripts, and need Python 3.11 or later. The second command runs the tests that
hold only for a production build, which rejects the development configuration that the other tests
load.

The `scripts/dev-*.sh` scenarios run the server end to end against local stand-ins for the chain,
the venues and the market-data vendors. Each script's header says what it does and what it needs.
The benchmarks of the sequencer's latency at 100,000 accounts are ignored by default, and need a
quiet machine. `sequencer::wait_bench` and `stats::launch_bench` give their commands in their module
documentation.

### The load test

The load test runs the server on a launch-scale book of 100,000 accounts, and loads it through its
API, its stream and its feeds:

- 2,000 traders behind 100 client addresses send signed orders, cancels, cancel-alls and close-alls;
- every stream subscriber that the API allows reads the stream;
- loopback stand-ins quote every launch market.

It runs at launch flow and at ten times launch flow, two minutes each. It prints each run's
latencies and the sequencer's busy share against the launch bar. The bar sets budgets for the time
from an order to its fill, from a price to its stamp and from a stamp to each subscriber. It also
sets a budget for the share of the time that the sequencer is busy. A run fails when a budget
breaks.

The test also prints the CPU and memory of the test's process, which holds the server, the
stand-ins and the screening source. The clients run in a second process. The `--ramp` option then
doubles the load each minute, and prints the load at which each budget first breaks.

At full size, the test takes about 4 GB of memory and about five cores, so run it in a quiet window:

```shell
nice ./scripts/dev-load.sh
```

The script's header lists the variables that size a smaller run.

### The recovery test

The recovery test writes a long log of launch flow on the same book through the server's sequencer.
It runs on a clock that skips ahead to each instruction. It then times each way that the server
comes back on that log:

- a full replay;
- a restart from a cache;
- a rotation member's replica build;
- turn handovers, with tails of up to about 512 MiB.

It prints a full replay of 30 days of launch flow against 30 minutes, projected from the replay's
rate over the launch flow. It prints a restart from the cache against 2 minutes, and each handover's
switch against 1 second.

A day of launch flow writes several gigabytes of log, so size the run to the disk that you have. The
script's header and the `sequencer::recovery_scale` module documentation describe how:

```shell
RECOVERY_LAUNCH_SECS=3600 nice ./scripts/dev-recovery-scale.sh
```

A leg of ten times launch flow follows the launch leg. It is a tenth as long, unless
`RECOVERY_TEN_TIMES_SECS` names its length, so the command above writes about an hour and six
minutes of log.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

<!-- prose-check -->
# engine-node

The `engine` binary runs the trading engine in the enclave, publishes its log and serves the API.

Run as a server, `engine` puts every incoming instruction in order, writes it to a public,
append-only log as a command, and then applies it to `engine-core`. A command's effect reaches no
client until the command is synced to disk. The server provides a REST API under `/v1` and a
WebSocket stream at `/v1/stream`, reads deposits from the custody vault, and takes prices from the
venues' feeds.

The server runs inside an enclave, a virtual machine whose memory the host machine can neither read
nor change. It signs checkpoints with a key that only the enclave holds. A checkpoint commits to the
state root, a fingerprint of the whole state.

The host machine controls the enclave's clock, disk and network, so the server trusts none of them
without a check. It takes its time from signed Roughtime readings, rejects a log that does not match
the vault's checkpoints, and terminates TLS inside the enclave.

## Usage

| Command | Purpose |
| --- | --- |
| `engine run` | Runs the trading server. |
| `engine replay` | Replays a published log, and checks every state root and checkpoint signature. |
| `engine carry` | Builds a carry file from a published log's checkpoint. At a move to a new vault, a new log takes its starting state from that file. |
| `engine flow-report` | Writes a JSON report of how trades in the markets that a research piece named fared after it was published. |
| `engine exit-proof` | Builds the proofs and vault calls with which an account recovers its funds through the vault's exit. |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. |
| `engine verify-response`, `engine verify-frames` | Check a saved signed answer, or a saved signed stream connection with the ML-DSA-65 signatures that cover its frames, against the attested address and ML-DSA-65 key. |
| `engine admin` | Signs the operator's administrative instructions and submits them over TLS pinned to the attested key. It also delivers secrets into the enclave. |
| `engine ct-watch` | Watches Certificate Transparency logs for a certificate for the API's domain whose key no verified attestation names. It runs outside the enclave. |
| `engine watch` | Replays the operator's log in its own copy. It pages the operator when a checkpoint that the vault accepted, or a log head that the on-chain `LogHeads` contract holds, does not match the replay. It runs outside the enclave and holds no key. |

[The `engine` command line](../../docs/command-line.md) describes the options of `run`, `replay`,
`carry`, `flow-report`, `exit-proof` and `admin`. It also gives the metrics that an operator watches
under load, and the secrets that a development build may read from the environment.
`engine <command> --help` lists every command's options.

Run a local server, with a simulated enclave, custody and prices, from the repository root:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

The server serves the API at `https://127.0.0.1:8080` with a self-signed certificate, and Prometheus
metrics at `http://127.0.0.1:9464/metrics`. It writes the log to `data/dev/log`. The configuration
file's keys `node.listen`, `metrics.listen` and `node.log_dir` change these. Configuration keys and
commands call a running trading server a node.

The server processes nothing until two of three public Roughtime servers agree on the time. It then
logs `first trusted time sample: sequencing started`. The [root README](../../README.md#running-it)
walks through this case and the others. The [API reference](../../docs/api.md) lists every endpoint,
and describes how to sign a request and how to verify a signed answer.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| Startup | `node/`, `config/`, `telemetry`, `sequencer_thread` | Loading and checking the configuration, starting each part of the server in order, and the sequencer's thread |
| Sequencing and the log | `sequencer/`, `root_worker/`, `log/`, `archive/`, `snapshot/`, `daily_snapshots/`, `authenticated/`, `replay_audit/` | Ordering and applying commands, the state root's worker thread, the segmented public log with its ML-DSA seals and journal MACs, the log's archive in object storage, recovery, snapshots, the daily snapshots and their archive, and replay |
| API | `api/`, `tls/`, `limits/`, `access/`, `withdrawals/` | The REST API and stream, TLS with a certificate from an ACME authority, rate limits, account screening and withdrawal authorisations |
| Reads | `history/`, `stats/`, `status`, `flow_report/` | The account history index, the price history cache, the dashboard statistics, the operating status, and the flow report |
| Enclave and time | `tee/`, `secrets/`, `handover/`, `clock`, `trusted_time/`, `roughtime/`, `verify/` | Attestation, sealed keys, delivered secrets, handing the keys to the next release, trusted time and attestation checks |
| Custody and the chain | `custody/`, `checkpoints/`, `log_heads/`, `log_check/`, `exit/`, `carry/`, `seed_relay/` | Deposits and the RPC quorum, checkpoint posting and reconciliation, on-chain log heads, the log check before withdrawals, exit proofs, the carried genesis at a move to a new vault, and the turn-seed relayer |
| Operator rotation | `standby/`, `standby_key/`, `liveness/` | Following the current operator, standby keys, the liveness rule that promotes a standby, and fixing the fallback seed of a turn that no relay seeded |
| Prices | `feeds/`, `benchmarks/` | Venue and market-data feeds, and the fetches behind dated benchmark rates |
| Operations | `metrics/`, `monitor/`, `storage/`, `alerts/`, `episodes`, `throttle`, `admin/`, `ct_watch/`, `watch/` | Metrics, self-monitoring, disk alerts, alert routing, `engine admin`, `engine ct-watch` and `engine watch` |

Each module's documentation describes how it works. The [runbooks](../../ops/runbooks/README.md)
hold the operator's procedures, and [`alerts.md`](../../ops/runbooks/alerts.md) lists every alert.

## Configuration

The server reads one TOML file, named by `--config` or `CONFIG_PATH`, with `config/dev.toml` as the
default. Every section rejects keys that it does not know.

| Sections | What they configure |
| --- | --- |
| `[node]`, `[logging]` | The API's address, the log directory and segment size, the checkpoint interval, client authentication, the replay's seal-checking threads, and the log level |
| `[api]` | Connection and request limits, timeouts, browser origins, the PROXY protocol and the ACME certificate |
| `[tee]`, `[operator]` | Attestation, the CPU models that a peer enclave's quote may come from, key sealing, the handover and secrets listeners, and the operator's public key |
| `[custody]`, `[checkpoints]`, `[log_heads]` | The vault, its RPC providers, the operator registry's contracts, checkpoint posting and log head posting |
| `[liveness]`, `[seed_relay]`, `[standby]` | A rotation member's liveness caller, the turn-seed relayer and standby mode |
| `[feeds]`, `[time]`, `[benchmarks]`, `[access]` | Price feeds, Roughtime servers, benchmark publishers and the screening source |
| `[history]`, `[stats]`, `[snapshots]`, `[daily_snapshots]`, `[archive]` | The history index and price history cache, dashboard retention, recovery snapshots, the daily snapshots and how long the host keeps them, and the bucket that keeps the log's archive and every daily snapshot, with the window of the log that the host keeps |
| `[metrics]`, `[alerts]` | The metrics listener, alert routing to webhooks, and the disk alerts' thresholds (`[alerts.storage]`) |
| `[genesis]` | The parameters, including portfolio margin's offset groups, and the markets that a new log starts with. A log's genesis is its first commands, which the server takes from this section. `[genesis.carry]` names the log whose MONKEY entitlements and awards the new log carries, and whose stakes the new log mirrors again. `[genesis.notes]` sets the senior notes' starting terms. |

- [`config/dev.toml`](../../config/dev.toml) runs everything against local simulations.
- [`config/anvil.toml`](../../config/anvil.toml) runs custody against the vault on an Anvil chain.
- [`config/release/`](../../config/release) holds the configuration for production and for each of
  staging's three operators. Each is a deployment's own settings, based on
  [`ops/runbooks/production-node.toml`](../../ops/runbooks/production-node.toml), with
  [`config/benchmark-publishers.toml`](../../config/benchmark-publishers.toml) and
  [`config/production-genesis.toml`](../../config/production-genesis.toml) appended to it.

The `[genesis]` section is part of the protocol. A log records the genesis that it started with, and
the server rejects a log whose genesis differs from the configuration's. **If you change
`[genesis]`, start with an empty log directory.**

The crate has three features:

- `production` rejects a simulated enclave, custody or price feed, and an API without an ACME
  certificate. It also rejects a genesis market that fewer venues quote than it requires, and a
  secret read from the environment. The release image is built with it.
- `short-turns` makes an operator's daily turn at running the trading server five minutes long, for
  development stacks. A `production` build does not compile with it.
- `ledger` lets `engine admin` sign on a Ledger over USB, which on Linux needs libudev. The release
  image is built without it.

## Testing

```shell
cargo test -p engine-node
cargo test -p engine-node --features production --lib production_build
```

The first command runs the unit tests and the integration tests in `tests/`, which replay the
crate's reference logs and check the production configuration templates. Two of them run Python
scripts, which need Python 3.11 or later. The second command runs the tests that hold only for
a production build, which rejects the development configuration that the other tests load.

The `scripts/dev-*.sh` scenarios run the server end to end against local stand-ins for the chain,
the venues and the market-data vendors. Each script's header says what it does and what it needs.
The sequencer's latency benchmarks at 100,000 accounts are ignored by default and need a quiet
machine. Their commands are in `sequencer::wait_bench`'s and `stats::launch_bench`'s documentation.

The load test and the recovery test run on a book of 100,000 accounts, at launch flow, the order
flow expected at launch, and at ten times it. Run them in a quiet window, and size the recovery test
to the disk you have. Each script's header and module documentation give the test's limits and the
variables that size it:

```shell
nice ./scripts/dev-load.sh
RECOVERY_LAUNCH_SECS=3600 nice ./scripts/dev-recovery-scale.sh
```

The load test puts 2,000 traders behind 100 client addresses on the API, stream and feeds. It fails
when a latency, or the share of time that the sequencer is busy, exceeds its limit. At full size it
takes about 4 GB of memory and about five cores.

The recovery test writes a log, and times each way that the server recovers from it. Its first leg
runs at launch flow for `RECOVERY_LAUNCH_SECS` seconds, 30 days by default, and a day of it writes
several gigabytes. Its second leg runs at ten times launch flow for `RECOVERY_TEN_TIMES_SECS`
seconds, a tenth of the first by default. The command above therefore writes 66 minutes of log.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

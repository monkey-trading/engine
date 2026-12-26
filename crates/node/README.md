<!-- prose-check -->
# engine-node

The `engine` binary runs the trading engine in the enclave, publishes its log and serves the API.

Run as a server, `engine` puts every instruction that it admits in order, writes it to a public,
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
| `engine run` | Runs the trading server. `engine <command> --help` lists any command's options. |
| `engine replay` | Replays a published log, and checks every state root and checkpoint signature. |
| `engine carry` | Builds a carry file from a published log's checkpoint. At a move to a new vault, a new log takes each account's MONKEY entitlement and every bug bounty award from that file. |
| `engine flow-report` | Writes a JSON report of how trades in the markets that a research piece named fared after it was published. |
| `engine exit-proof` | Builds the proofs and vault calls with which an account recovers its funds through the vault's exit. |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. An attestation is a report, signed by the processor, of the code that the enclave runs and the keys that it holds. |
| `engine verify-response`, `engine verify-frames` | Check a saved signed answer, or a saved signed stream connection with the ML-DSA-65 signatures that cover its frames, against the attested address and ML-DSA-65 key. |
| `engine admin` | Signs the operator's administrative instructions and submits them over TLS pinned to the attested key. It also delivers secrets into the enclave. |
| `engine ct-watch` | Watches Certificate Transparency logs for a certificate for the API's domain whose key no verified attestation names. It runs outside the enclave. |
| `engine watch` | Replays the operator's log in its own copy. It raises an alert when a checkpoint that the vault accepted, or a log head that the on-chain `LogHeads` contract holds, does not match the replay. It runs outside the enclave and holds no key. |

[The `engine` command line](../../docs/command-line.md) describes the options of `run`, `replay`,
`carry`, `flow-report`, `exit-proof` and `admin`. It also gives the metrics that an operator watches
under load, and the secrets that a development build may read from the environment.

Run a local server, with a simulated enclave, custody and prices, from the repository root:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

The server serves the API at `https://127.0.0.1:8080` with a self-signed certificate, and Prometheus
metrics at `http://127.0.0.1:9464/metrics`. It writes the log to `data/dev/log`. The configuration
keys `node.listen`, `metrics.listen` and `node.log_dir`, which call the server a node, change these.

The server processes nothing until two of three public Roughtime servers agree on the time. It then
logs `first trusted time sample: sequencing started`. The [root README](../../README.md#running-it)
walks through this case and the others. The [API reference](../../docs/api.md) lists every endpoint,
and describes how to sign a request and how to verify a signed answer.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| Startup | `node/`, `config/`, `telemetry`, `sequencer_thread` | Loading and checking the configuration, and starting each part of the server in order. The thread of the sequencer, the part of the server that orders instructions. |
| Sequencing and the log | `sequencer/`, `root_worker/`, `log/`, `archive/`, `snapshot/`, `daily_snapshots/`, `authenticated/`, `replay_audit/` | Ordering and applying commands, and the state root's worker thread. The segmented public log, with its ML-DSA seals and journal MACs, and its archive in object storage. Recovery, snapshots, the daily snapshots and their archive, and replay. |
| API | `api/`, `tls/`, `limits/`, `access/`, `withdrawals/` | The REST API and stream, TLS with a certificate from an ACME authority, rate limits, account screening and withdrawal authorisations |
| Reads | `history/`, `stats/`, `status`, `flow_report/` | The account history index, the price history cache, the dashboard statistics, the operating status, and the flow report |
| Enclave and time | `tee/`, `secrets/`, `handover/`, `clock`, `trusted_time/`, `roughtime/`, `verify/` | Attestation, sealed keys, delivered secrets, handing the keys to the next release, trusted time and attestation checks |
| Custody and the chain | `custody/`, `checkpoints/`, `log_heads/`, `log_check/`, `exit/`, `carry/`, `seed_relay/` | Deposits and the RPC quorum, checkpoint posting and reconciliation, and on-chain log heads. The log check before withdrawals, and exit proofs. The carried genesis at a move to a new vault, and the turn-seed relayer. |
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
| `[history]`, `[stats]`, `[snapshots]`, `[daily_snapshots]`, `[archive]` | The history index, the price history cache, dashboard retention and recovery snapshots. The daily snapshots, and how long the host keeps each one. The bucket that keeps the log's archive and every daily snapshot, and how much of the log the host keeps. |
| `[metrics]`, `[alerts]` | The metrics listener, alert routing to webhooks, and the disk alerts' thresholds (`[alerts.storage]`) |
| `[genesis]` | The parameters and the markets that a new log starts with. A log's genesis is its first commands, which the server takes from this section. The parameters include portfolio margin's offset groups, sets of markets whose offsetting positions lower the margin that an account must hold. `[genesis.carry]` names the log whose MONKEY entitlements and awards the new log carries, and whose staking events the new log reads again. `[genesis.notes]` sets the starting terms of the senior notes, loans to the house that pay a coupon. |

- [`config/dev.toml`](../../config/dev.toml) runs everything against local simulations.
- [`config/anvil.toml`](../../config/anvil.toml) runs custody against a local Anvil chain's vault.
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

The first command runs the unit tests, and the integration tests in `tests/` that replay the crate's
reference logs and check the production configuration templates. Two of those files run Python
scripts, which need Python 3.11 or later. The second command runs the tests for a production build,
which rejects the development configuration that the other tests load.

The `scripts/dev-*.sh` scenarios run the server end to end against local stand-ins for the chain,
venues and data vendors, as their headers describe. Latency benchmarks at 100,000 accounts, in
`sequencer::wait_bench` and `stats::launch_bench`, are ignored by default and need a quiet machine.

Launch flow is the order flow expected at launch. The load and recovery tests run on a book of
100,000 accounts, at launch flow and at ten times it, in a quiet window. The script headers and the
`load_scenario` and `sequencer::recovery_scale` modules document their limits.

The load test sends orders from 2,000 traders behind 100 client addresses through the API, while
subscribers read the stream and local stand-ins quote every market. It fails when a latency, or the
share of time that the sequencer is busy, exceeds its limit. It takes about 4 GB and five cores:

```shell
nice ./scripts/dev-load.sh
```

The recovery test writes a log, and times each way that the server recovers from it. It writes
`RECOVERY_LAUNCH_SECS` seconds at launch flow, 30 days by default, then `RECOVERY_TEN_TIMES_SECS` at
ten times it, a tenth as long by default. It then saves a recovery cache and writes five more
minutes. A day at launch flow writes several gigabytes, so size the run to the disk you have. The
command below writes about 71 minutes of flow:

```shell
RECOVERY_LAUNCH_SECS=3600 nice ./scripts/dev-recovery-scale.sh
```

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

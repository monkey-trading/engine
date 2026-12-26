<!-- prose-check -->
# engine-node

The `engine` binary, which runs the trading engine inside the enclave, publishes its log and serves
the API.

Run as a server, `engine` puts every incoming command in order, writes the command to a public,
append-only log, and then applies it to `engine-core`. A command's effect reaches no client until
the command is synced to disk. The server signs checkpoints of the state root with a key that only
its enclave holds. It serves the REST API and the WebSocket stream, reads deposits from the custody
vault, and takes prices from the venues' feeds.

The host machine controls the enclave's clock, disk and network, so the server trusts none of them
without a check. It takes its time from signed Roughtime readings, rejects a log that does not match
the vault's checkpoints, and terminates TLS inside the enclave.

## Usage

| Command | Purpose |
| --- | --- |
| `engine run` | Runs the trading server. |
| `engine replay` | Replays a published log, and checks every state root and checkpoint signature. |
| `engine carry` | Builds the carry file that a new log's genesis takes from a published log's checkpoint. |
| `engine flow-report` | Writes a JSON report of the fills that a research piece's legs drew. |
| `engine exit-proof` | Builds the proofs and vault calls with which an account recovers its funds through the vault's exit. |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. |
| `engine verify-response`, `engine verify-frames` | Check a saved signed answer, or a saved signed stream connection, against the attested address and ML-DSA-65 key. |
| `engine admin` | Signs the operator's administrative instructions and submits them over TLS pinned to the attested key. It also delivers secrets into the enclave. |
| `engine ct-watch` | Watches Certificate Transparency logs for a certificate for the API's domain that no verified attestation names. It runs outside the enclave. |
| `engine watch` | Replays the operator's log in its own copy, and raises an alert when the vault's checkpoints or `LogHeads` differ from it. It runs outside the enclave and holds no key. |

[The `engine` command line](../../docs/command-line.md) describes the options of `run`, `replay`,
`carry`, `flow-report` and `exit-proof`. `engine <command> --help` lists every command's options.

To run a local server with a simulated enclave, custody and prices, run this from the repository
root:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

The server serves the API at `https://127.0.0.1:8080` with a self-signed certificate, and metrics at
`http://127.0.0.1:9464/metrics`. It writes the log to `data/dev/log`. `node.listen`,
`metrics.listen` and `node.log_dir` change these. Configuration keys and commands call a running
trading server a node.

The server processes nothing until two of three public Roughtime servers agree on the time. It then
logs `first trusted time sample: sequencing started`. The [root README](../../README.md#running-it)
walks through this case and the others, and the [API reference](../../docs/api.md) lists every
endpoint. [The command line](../../docs/command-line.md#engine-run) gives the metrics that an
operator watches under load.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| Startup | `node/`, `config/`, `telemetry`, `sequencer_thread` | Loading the configuration, starting each part of the server in order, and the sequencer's thread |
| Sequencing and the log | `sequencer/`, `root_worker/`, `log/`, `archive/`, `snapshot/`, `daily_snapshots/`, `authenticated/`, `replay_audit/` | Ordering and applying commands, the state root's worker thread, the segmented public log with its ML-DSA seals and journal MACs, the log's archive in object storage, recovery, snapshots, the daily snapshots and their archive, and replay |
| API | `api/`, `tls/`, `limits/`, `access/`, `withdrawals/` | The REST API and stream, TLS with a certificate from an ACME authority, rate limits, account screening and withdrawal authorisations |
| Reads | `history/`, `stats/`, `status`, `flow_report/` | The account history index, the price history cache, the dashboard statistics, the operating status, and the flow report |
| Enclave and time | `tee/`, `secrets/`, `handover/`, `clock`, `trusted_time/`, `roughtime/`, `verify/` | Attestation, sealed keys, delivered secrets, handing the keys to the next release, trusted time and attestation checks |
| Custody and the chain | `custody/`, `checkpoints/`, `log_heads/`, `log_check/`, `exit/`, `carry/`, `seed_relay/` | Deposits and the RPC quorum, checkpoint posting and reconciliation, log heads, the log check before withdrawals, exit proofs, the carried genesis at a move to a new vault, and the turn-seed relayer |
| Operator rotation | `standby/`, `standby_key/`, `liveness/` | Following the current operator, standby keys, the liveness rule that promotes a standby, and fixing the fallback seed of a turn that no relay seeded |
| Prices | `feeds/`, `benchmarks/` | Venue and market-data feeds, and the fetches behind dated benchmark rates |
| Operations | `metrics/`, `monitor/`, `storage/`, `alerts/`, `episodes`, `throttle`, `admin/`, `ct_watch/`, `watch/` | Metrics, self-monitoring, disk alerts, alert routing, `engine admin`, `engine ct-watch` and `engine watch` |

Each module's documentation describes how it works. The [runbooks](../../ops/runbooks/README.md)
hold the operator's procedures, and [`ops/runbooks/alerts.md`](../../ops/runbooks/alerts.md) lists
every alert.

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
| `[genesis]` | The parameters, including portfolio margin's offset groups, and the markets that a new log's first start sequences. `[genesis.carry]` names the log whose MONKEY and awards the genesis carries and whose stakes it mirrors again, and `[genesis.notes]` the senior notes' starting terms. |

[`config/dev.toml`](../../config/dev.toml) runs everything against local simulations, and
[`config/anvil.toml`](../../config/anvil.toml) runs custody against the vault on a local Anvil
chain. [`config/release/`](../../config/release) holds the configuration for production and for
each of staging's three operators.

Each such configuration is a deployment's node sections, starting from
[`ops/runbooks/production-node.toml`](../../ops/runbooks/production-node.toml), followed by
[`config/benchmark-publishers.toml`](../../config/benchmark-publishers.toml) and
[`config/production-genesis.toml`](../../config/production-genesis.toml).

The `[genesis]` section is part of the protocol. A log records the genesis that it started with, and
the server rejects a log whose genesis differs from the configuration's. If you change `[genesis]`,
start with an empty log directory.

In a development build, a webhook URL (`url_env`), a vendor's API key (`api_key_env`), and Alpaca's
key ID and secret key (`key_pair`'s `key_id_env` and `secret_key_env`) may come from environment
variables. A production build rejects these variables, and takes those values only as secrets
delivered into the enclave. The one exception is a standby, which runs outside any enclave.

The crate has three features:

- `production` rejects a simulated enclave, custody or price feed, and an API without an ACME
  certificate. It also rejects a genesis market that fewer venues quote than it requires, and a
  secret read from the environment. The release image is built with it.
- `short-turns` makes an operator's turn five minutes long for development stacks. A `production`
  build does not compile with it.
- `ledger` lets `engine admin` sign on a Ledger over USB, which on Linux needs libudev. The release
  image is built without it.

## Testing

```shell
cargo test -p engine-node
cargo test -p engine-node --features production --lib production_build
```

The first command runs the unit tests and the integration tests in `tests/`, which replay the
crate's reference logs and check the production configuration templates. Two of those test files run
Python scripts, and need Python 3.11 or later. The second command runs the tests that hold only for
a production build, which rejects the development configuration that the other tests load.

The `scripts/dev-*.sh` scenarios run the server end to end against local stand-ins for the chain,
the venues and the market-data vendors. Each script's header says what it does and what it needs.
The benchmarks of the sequencer's latency at 100,000 accounts are ignored by default and need a
quiet machine. `sequencer::wait_bench` and `stats::launch_bench` give their commands in their module
documentation.

The load test, `nice ./scripts/dev-load.sh`, runs the server on a launch-scale book of 100,000
accounts, with 2,000 traders behind 100 client addresses. It loads the API, stream and feeds at
launch flow and at ten times launch flow, and fails when a latency budget breaks. At full size it
takes about 4 GB of memory and about five cores, so run it in a quiet window.

The recovery test, `scripts/dev-recovery-scale.sh`, writes a long log of launch flow on the same
book, and times each way that the server comes back on it. A day of launch flow writes several
gigabytes of log. With `RECOVERY_LAUNCH_SECS=3600`, the test writes about an hour and six minutes of
log, since a leg of ten times launch flow, a tenth as long, follows the launch leg.

Each test's script header and module documentation give its budgets and the variables that size it.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

<!-- prose-check -->
# engine-node

`engine-node` builds `engine`, the binary that runs the trading engine and publishes its log.

Run as a server, `engine` puts every instruction that it admits in order, and writes it to a public,
append-only log as a command. It then applies the command to `engine-core`, the crate that holds the
trading rules. A command's effect reaches no client until the command is synced to disk. The server
provides a REST API under `/v1` and a WebSocket stream at `/v1/stream`, reads deposits from the
on-chain vault that holds clients' funds, and takes prices from venue feeds.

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
| `engine carry` | Builds a carry file from a published log's checkpoint. At a move to a new vault, a new log takes each account's MONKEY entitlement and every bug bounty award from that file. |
| `engine flow-report` | Writes a JSON report on how trades fared after a research piece was published, in the markets that the piece named. A research piece is a published market analysis. |
| `engine guest-inputs` | Writes the inputs that the replay dispute's guest proves, for steps of a published log, each beside the statement that its proof must make ([guest/README.md](../../guest/README.md)). |
| `engine exit-proof` | Builds the proofs and vault calls with which an account claims its funds through the vault's exit. If the server stops posting checkpoints for long enough, anyone can start the exit, which pays claims from the vault's funds. |
| `engine verify-attestation` | Checks an enclave's attestation against a release manifest. An attestation is a report, signed by the processor, of the code that the enclave runs and the keys that it holds. |
| `engine verify-response`, `engine verify-frames` | Check a saved signed answer, or a saved signed stream connection with the ML-DSA-65 signatures that cover its frames, against the attested address and ML-DSA-65 key. |
| `engine admin` | Signs the operator's administrative instructions and submits them over TLS pinned to the attested key. It also delivers secrets into the enclave. |
| `engine ct-watch` | Watches Certificate Transparency logs for a certificate for the API's domain whose key no verified attestation names. It runs outside the enclave. |
| `engine watch` | Follows the operator's log into its own copy, and replays it. A log head is a signed record of the log's length and digest. The watcher raises an alert when a checkpoint that the vault accepted, or a log head that the on-chain `LogHeads` contract holds, does not match the replay. With `[availability]`, it holds its copy to the ranges of the log that are published on chain. With a challenger key of its own, it challenges a range that the operator has not served. With a responder key of its own, it publishes a challenged range from its copy when the operator has not. With `--release`, it starts from a short config, and reads the deployment's contracts, operators and archive from the release's configurations of the trading server. It runs outside the enclave and holds none of the operator's keys. |
| `engine vote` | Votes a MONKEY staker's stake in the price challenges of the `PriceVote` contract. It judges each challenged quote from the watcher's copy of the log and the venue's published history, then commits, reveals, resolves, settles and claims. It runs beside `engine watch`, from the same config, and holds none of the operator's keys. |
| `engine <command> --help` | Lists every option of a command. |

[The `engine` command line](../../docs/command-line.md) describes the options of the commands that
need more than a line. It also gives the metrics that an operator watches under load, and the
secrets that a development build may read from the environment.

Run a local server, with a simulated enclave, custody and prices, from the repository root:

```shell
cargo run -p engine-node -- run --config config/dev.toml
```

The server serves the API at `https://127.0.0.1:8080` with a self-signed certificate, and Prometheus
metrics at `http://127.0.0.1:9464/metrics`. It writes the log to `data/dev/log`. Configuration keys
call a running trading server a node. `node.listen`, `metrics.listen` and `node.log_dir` set the
API's address, the metrics address and the log directory.

The server processes nothing until two of three public Roughtime servers agree on the time. It then
logs `first trusted time sample: sequencing started`. The [root README](../../README.md#running-it)
walks through this case and the others. The [API reference](../../docs/api.md) lists every endpoint
with its request body and answer, and describes how to sign a request and verify a signed answer.

## Layout

| Area | Modules | Responsibility |
| --- | --- | --- |
| Startup | `node/`, `config/`, `telemetry`, `sequencer_thread` | These modules load and check the configuration, and start each part of the server in order. They also run the thread of the sequencer, the part of the server that orders instructions. |
| Sequencing and the log | `sequencer/`, `root_worker/`, `log/`, `archive/`, `snapshot/`, `daily_snapshots/`, `authenticated/`, `replay_audit/` | These modules order and apply commands, and run the state root's worker thread. They write the segmented public log and its archive in object storage. The log carries ML-DSA-65 signatures over its commands, and message authentication codes (MACs) that a key inside the enclave computes over its entries. These modules also handle recovery, snapshots, the daily snapshots and their archive, and replay. |
| API | `api/`, `tls/`, `limits/`, `access/`, `withdrawals/` | The REST API and stream, requests wrapped to the enclave's encryption key, TLS with a certificate from an ACME authority, rate limits, account screening and withdrawal authorisations |
| Reads | `history/`, `stats/`, `status`, `flow_report/` | The account history index, the price history cache, the dashboard statistics, the operating status, and the flow report |
| Enclave and time | `tee/`, `secrets/`, `handover/`, `clock`, `trusted_time/`, `roughtime/`, `verify/` | Attestation, sealed keys, delivered secrets, handing the keys to the next release, trusted time and attestation checks |
| Custody and the chain | `custody/`, `checkpoints/`, `log_heads/`, `log_check/`, `exit/`, `carry/`, `seed_relay/`, `availability/`, `price_challenges` | These modules read deposits through a quorum of RPC providers, post and reconcile checkpoints, and post log heads on chain. They answer availability challenges of the server's checkpoints. A member between its turns and a standby answer from their copies of the log when the trading server in office has not. They also raise an alert while a price challenge holds one. While a daily turn of two or more members is in effect, they require another rotation member to verify the log before the enclave signs a withdrawal. They build exit proofs, and the carry file for a move to a new vault. They also relay the random seed from Ethereum that draws each daily operator turn. |
| Operator rotation | `standby/`, `standby_key/`, `liveness/` | Operators take daily turns at running the trading server. These modules follow the current operator, and keep standby keys, which a promotion can make the vault's signing key. They run the liveness rule that promotes a standby once the operator misses its heartbeats. When no relayer has delivered a turn's seed from Ethereum, they set a substitute seed for it. |
| Prices | `feeds/`, `benchmarks/` | Venue and market-data feeds, and the fetches behind dated benchmark rates |
| Operations | `metrics/`, `monitor/`, `storage/`, `alerts/`, `episodes`, `throttle`, `admin/`, `ct_watch/`, `watch/`, `vote/` | Metrics, self-monitoring, disk alerts, alert routing, `engine admin`, `engine ct-watch`, `engine watch` and `engine vote` |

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
| `[liveness]`, `[seed_relay]`, `[standby]` | A rotation member's liveness caller, which promotes a standby once the operator misses its heartbeats, the turn-seed relayer and standby mode |
| `[feeds]`, `[time]`, `[benchmarks]`, `[access]` | Price feeds, Roughtime servers, benchmark publishers and the screening source |
| `[history]`, `[stats]`, `[snapshots]`, `[daily_snapshots]`, `[archive]` | These sections configure the history index, the price history cache, dashboard retention and recovery snapshots. They set the daily snapshots, and how long the host keeps each one. They name the bucket that keeps the log's archive and every daily snapshot, and set how much of the log the host keeps. |
| `[metrics]`, `[alerts]` | The metrics listener, alert routing to webhooks, and the disk alerts' thresholds (`[alerts.storage]`) |
| `[genesis]` | The parameters and the markets that a new log starts with. A log's genesis is its first commands, which the server takes from this section. The section is part of the protocol. A log records the genesis that it started with. Margin is the collateral that an account must hold against its positions. The house is the account that takes the other side of every trade. The parameters include portfolio margin's offset groups, sets of markets whose offsetting positions lower an account's margin. `[genesis.carry]` names the log whose MONKEY entitlements and awards the new log carries, and whose staking events the new log reads again. `[genesis.notes]` sets the starting terms of the senior notes, loans to the house that pay a coupon. |

- [`config/dev.toml`](../../config/dev.toml) runs everything against local simulations.
- [`config/anvil.toml`](../../config/anvil.toml) runs custody against a local Anvil chain's vault.
- [`config/release/`](../../config/release) holds the node sections of production and of staging's
  three operators, each based on [`production-node.toml`](../../ops/runbooks/production-node.toml).
  None holds `[genesis]`. A release appends
  [`benchmark-publishers.toml`](../../config/benchmark-publishers.toml) and
  [`production-genesis.toml`](../../config/production-genesis.toml) to each, and ships the result.

**A log made under another `[genesis]` is rejected, so change `[genesis]` only on an empty log.**

The crate has four features:

| Feature | Effect |
| --- | --- |
| `production` | Rejects a simulated enclave, custody or price feed, and an API without an ACME certificate. It also rejects a genesis market that fewer venues quote than the market requires, and a secret read from the environment. When it starts a new log, it also rejects a configuration in which no connection quotes a source that a market's listing names. The release image is built with it. |
| `short-turns` | Makes an operator's daily turn five minutes long, for development stacks. A `production` build does not compile with it. |
| `short-horizon` | Sets the dispute's horizon at 2^8 units instead of 2^32, for development stacks. A `production` build does not compile with it. |
| `ledger` | Lets `engine admin` sign on a Ledger over USB, which on Linux needs libudev. The release image is built without it. |

## Testing

```shell
cargo test -p engine-node
cargo test -p engine-node --features production --lib production_build
```

The first command runs the unit tests and every integration test in `tests/`. Among other checks,
the integration tests replay the crate's reference logs and check the production configuration
templates. Two of them run Python scripts, which need Python 3.11 or later. The second command runs
the tests for a production build, which rejects the development configuration that the others load.

The `scripts/dev-*.sh` scenarios run the server end to end against local stand-ins for the chain,
venues and data vendors. Each script's header says what the script does and what it needs. The
latency benchmarks at 100,000 accounts, in `sequencer::wait_bench` and `stats::launch_bench`, are
ignored by default and need a quiet machine. Their modules' documentation gives their commands.

Launch flow is the order flow expected at launch. The load and recovery tests run on a book of
100,000 accounts, at launch flow and at ten times launch flow. Run both in a quiet window. Their
scripts' headers list the variables that size a smaller run, and the `load_scenario` and
`sequencer::recovery_scale` modules document each test's limits. Each test does the following:

| Test | What it does |
| --- | --- |
| Load | Sends orders from 2,000 traders behind 100 client addresses through the API, while subscribers read the stream and local stand-ins quote every market. It fails when a latency, or the share of time that the sequencer is busy, exceeds its limit. At full size, it takes about 4 GB of memory and about five cores. |
| Recovery | Writes a log, then times each way that the server recovers from it, and prints each recovery time against its limit. Its first leg runs at launch flow for `RECOVERY_LAUNCH_SECS` seconds, which is 30 days by default. Its second leg runs at ten times launch flow for `RECOVERY_TEN_TIMES_SECS` seconds, by default a tenth of the first. It then saves a recovery cache, and writes five more minutes of flow. |

The load test prints each limit that it checks, for both runs, beside the value it measured:

```shell
nice ./scripts/dev-load.sh
```

**A day at launch flow writes several gigabytes of log, so size the recovery run to the disk that
you have.** The following run writes about 71 minutes of flow:

```shell
RECOVERY_LAUNCH_SECS=3600 nice ./scripts/dev-recovery-scale.sh
```

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

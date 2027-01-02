<!-- prose-check -->
# The `engine` command line

This page describes the options of the `engine` subcommands that need more than a line, one section
for each. It also gives the metrics that an operator watches under load, and the secrets that a
development build may read from the environment. A development build is one built without the
`production` feature.

The [`engine-node` README](../crates/node/README.md) lists every subcommand, and
`engine <command> --help` lists each command's options. Configuration keys and commands call a
running trading server a node. The trading server runs inside an enclave, a virtual machine whose
memory the host machine can neither read nor change. The vault is the on-chain contract that holds
clients' funds. A log's genesis is the commands that start it.

A release is the enclave's code and configuration, which the vault's governance names as current.
Each time governance names a release, that release enters a new generation. Keys sealed in an
earlier generation can then no longer be opened.

## `engine run`

`engine run` runs the trading server. It takes these options:

- `--new-key` creates and seals new keys for a release that has none. Sealing encrypts a key so that
  only the same release can open it, on the same processor and in the same release generation. **The
  vault must then register the new signing key, so use `--new-key` only for a first deployment or
  after a compromise.**
- `--predecessor <host:port>` makes the release being started take the keys from the running
  release at that address. The vault must first make the release being started current.
- `--standby` follows the current operator as a standby copy.
- `--frozen` rejects every client `POST` and `DELETE` request with 503, while reads and the stream
  still answer. A move to a new vault starts a new log. Before the move, the old log's trading
  server is restarted with `--frozen`. The new log's trading server runs with `--frozen` until
  public trading opens.

### Secrets from the environment

In a development build, `engine run` may read some secrets from environment variables. Each of these
configuration fields names an environment variable:

- `url_env`, for a webhook URL;
- `api_key_env`, for a vendor's API key;
- `key_pair`'s `key_id_env` and `secret_key_env`, for Alpaca's key ID and secret key.

A production build rejects these fields, and takes those values only as secrets delivered into the
enclave. The one exception is a standby, which runs outside any enclave.

### Metrics under load

The sequencer is the part of the trading server that puts instructions in order, and gives each a
timestamp. Under load, an operator watches four latency histograms and a counter on the running
server's metrics listener. The Grafana dashboard in [`ops/grafana/`](../ops/grafana/) shows all
five:

- `engine_price_to_stamp_seconds`, the time from a venue quote's receipt until the sequencer gives
  it a timestamp;
- `engine_api_request_seconds`, the time from the API admitting a signed request to its reply;
- `engine_api_market_order_seconds`, the same time for each market order that filled;
- `engine_stream_lag_seconds`, the time from a command's timestamp until the server sends it to
  each stream subscriber;
- `engine_sequencer_busy_seconds_total`, which grows by the time that the sequencer's thread spends
  working, so that its rate is the share of the time that the thread is busy.

The server also times each market order that filled in eight stages. Each stage has a histogram
named `engine_api_market_order_<stage>_seconds`. The sequencer records commands in batches, and
the reply to an order waits until the log holds its batch on disk. The stages are listed in the
sequence that an order passes through them, from admission to the reply:

- `admission` is admitting the request and screening the account.
- `queue` is the wait for the sequencer to take the command.
- `batch` is the time the sequencer takes to prepare the order's batch for the log.
- `sync` is the log writing the batch and syncing it to disk.
- `release` is the sequencer sending the reply once the batch is on disk.
- `deliver` is the reply reaching the API handler.
- `view` is reading the trader's view of the fill.
- `durable` is the wait for the log to hold every command that the view showed.

The server also encodes and signs the reply, which no stage covers.
`engine_api_market_order_own_seconds` is each order's time in `engine_api_market_order_seconds` less
`sync` and `durable`, the two stages that a slow disk lengthens. It includes the encoding and
signing.

## `engine replay`

`engine replay` replays a published log, and checks every state root and checkpoint signature. A
replay applies each command again with this repository's code. The trading server signs a checkpoint
at intervals. A checkpoint commits to the state root, a hash of the whole state at that point in the
log. `--log` names the log, in any of these forms:

- a log directory, a downloaded archive or a single log file;
- the archive at a trading server's URL, which the replay downloads through the server and the
  bucket that the server redirects to;
- a log's URL in the archive's bucket, `<public origin>/log/<chain id>/<vault>/`, which the replay
  reads from the bucket alone. `<public origin>` is the bucket's public URL, `<chain id>` is the
  chain's id, and `<vault>` is the vault's address in lower case. `--seq` and `--state-root` then
  give the vault's latest checkpoint, its `latestSeq` and `latestRoot`. The replay reads the log
  from the bucket up to that checkpoint.

The enclave signs each command. A command's seal is the enclave's ECDSA signature over a chained
digest of the command, its timestamp and its events. A log's deployment is the chain and the vault
that it belongs to. A signer epoch is a period in which the vault accepts one signing key pair.

A run is the longest stretch of consecutive commands within one checkpoint interval whose seals
share a format, and name the same signing key, deployment and signer epoch.

The replay checks every command's chained digest and every seal's format. It checks in full the
first and last seal of each run, and the last seal authenticates every command in the run. The
enclave also writes `pq` seals into the log, each an ML-DSA-65 signature that covers the log up to a
command. The output line after the list of checkpoint signing keys says how far the `pq` seals cover
the log.

The main options are these, and `engine replay --help` lists every option:

- `--attestation` requires every checkpoint signing key to belong to an enclave whose attestation
  verifies against a `--release` manifest. An attestation is a report, signed by the processor, of
  the code that an enclave runs and the keys that it holds. `--processor` names the processor's
  product line.
- With `--attestation`, each key's `pq` seals must verify under the ML-DSA key that its attestation
  names. The commands after the last `pq` seal are covered only by their ECDSA seals, and the
  output line counts them.
- `--signer` pins one signing key, and `--pq-key` names that key's ML-DSA key file.
- `--every-seal` checks every seal in full, on one thread per core, or on the number of threads that
  `--replay-workers` names.
- `--snapshots <dir>` replays a log directory in ranges that run in parallel, from a directory of
  daily snapshots. A trading server with `[daily_snapshots]` serves them at
  `/v1/archive/snapshots/`. `--jobs` sets how many ranges run at once.
- `--snapshots` also takes the server's URL. The replay then downloads each listed snapshot through
  the server and the bucket that the server redirects to.
- `--carry-source <log>` also checks a log whose genesis carried another log's state. It checks the
  carried state against the carry source's signed checkpoint.
- `--archive-config <node config>` first puts back into a log directory the segments that a trading
  server's local window removed from its host. The local window is the recent part of the log that
  a server keeps on its host once its archive holds the rest. The option takes the segments from
  the bucket that the configuration's `[archive]` names.
- `--carry-source-archive-config` does the same for the carry source.
- `--custody-config <node config>` names a trading server's configuration, and checks the log's
  signing keys against the history that its vault has finalized. It requires `--signer`, and cannot
  be combined with `--attestation`.
- `--micro-steps` runs every command again unit by unit, as a replay dispute dissects it. It prints
  each command's units and the most state entries that one of its units read. The paragraphs from
  "A replay dispute" on describe disputes and units.
- `--witness`, beside `--micro-steps`, runs each unit again from a pruned witness. It applies to
  [protocol version](../crates/core/src/protocol/versions.rs) V116 and later.

With `--snapshots`, each snapshot is checked against its checkpoint's signed root. With
`--custody-config` as well, each snapshot's hybrid signature is checked against the key pair that
the vault records for its signer epoch. A hybrid signature is an ECDSA signature and an ML-DSA-65
signature over the same data.

Each range checks its seals as a whole replay does, against the keys that `--attestation`,
`--signer` and `--pq-key` name. With `--every-seal`, each range uses `--replay-workers` threads of
its own.

A replay dispute would challenge a checkpoint whose root the published commands do not produce. It
narrows the disagreement to one command, and then to one unit of that command, a step that a proof
can check. No dispute contract or prover runs one, as
[Replay disputes](security-model.md#replay-disputes) describes. `engine replay` makes the same
checks on the replaying machine.

With `--micro-steps`, the units of each command must together produce the events that the log holds
for that command. Their chained digest must equal the command's digest in the log. The state at each
checkpoint must have that checkpoint's root.

A witness is the part of the state that a unit reads, proven against the state root. With
`--witness`, the witness holds the state of the accounts that the unit reads, as an honest party to
a dispute would list them. It is padded with accounts that do not change the result.

A continuation is the saved state of a command between two of its units. Each unit run from the
witness must reach the same state root, and the same hash of its continuation, as the whole replay.

An activation is the command that moves a log to a new protocol version. Two kinds of activation
run as a walk, a pass over the state that spans many units. A markout is the measure of how far the
index moves after a fill. One walk counts each account's orders, markouts and bets, and the other
moves stored collections into a new layout.

A unit run from a witness is rejected when it is part of either walk. The custody state is the
engine's record of the vault's deposits. Under protocol versions up to V118, a unit that changes the
custody state or the finalised frontier is also rejected, and so is the unit that starts the custody
indexes. The replay counts the rejected units, and prints how many there were.

## `engine carry`

`engine carry` builds the carry file from a published log's checkpoint, and prints what it carries.
A move to a new vault starts a new log. The new log's genesis takes from the carry file each
account's MONKEY entitlement and every bug bounty award.

The file also holds the source log's total amount staked, and the block up to which the source read
the staking contract. The new log reads the contract's events again, from the contract's deployment
up to that block. At that block, the block's hash must match the source's, and the stakes that the
new log rebuilds must add up to the source's total.

These options set the carry:

- `--log` names the source log, as a directory or as a trading server's URL.
- `--seq` names the checkpoint to carry from, which must be the one that the source vault last
  accepted. Without it, the command takes the log's last checkpoint.
- `--out` names the file to write, which must not exist yet. Without it, the file goes to standard
  output.
- `--check` only checks that the checkpoint can be carried. It writes nothing, and fails naming the
  first refusal.
- `--archive-config <node config>` first puts back the segments that a trading server's local window
  removed from a log directory, as `engine replay` does.

## `engine flow-report`

`engine flow-report` measures how a research piece's trading ideas fared after publication. A
research piece is a published market analysis. Each of the piece's legs is a market and a side. The
report collects the trades on those legs from the piece's publication on, and compares them with the
same legs' trades in the window before publication, the baseline. It names no account.

The index is the price that the trading server computes from the venues' quotes. The report measures
each trade's markout, which compares the index when the trade filled with the index at a later time.
The horizon is how long after the fill that later time is, and the report's horizons are 5 seconds,
1 hour and 1 day. The horizon's time is the fill's time plus the horizon.

The trading server measures markouts in some of the commands that it processes. The report takes
each horizon's markout from the first command that meets all of these conditions:

- the trading server measures markouts in it;
- it comes at or after the horizon's time;
- the market has an index at it.

That command settles the horizon, and its index sets the markout. If no such command comes within 5
seconds of the horizon's time, the report marks the market as unable to trade at the horizon.

The trading server's toxicity score rates each account by the markouts of its fills at 5 seconds.
The report computes and clamps each markout as the score does, to at most 1,000 basis points either
way. A basis point is a hundredth of a percent. Where the report cannot measure a markout, it says
why:

- the market could not trade at the horizon;
- the log ends before the horizon;
- for a trade before publication, the horizon ends after the piece was published;
- for a trade before publication, the command that settles the horizon comes at or after
  publication.

In the last two cases, that horizon's markout is left out of the baseline's mean for that horizon.
The trade's other horizons still count.

These options set the report:

- `--log` names the log, as `engine carry` takes it.
- `--published` gives the time of publication, as an RFC 3339 time or in Unix milliseconds.
- `--leg MARKET:DIRECTION` names a leg, by the market's id, or by the symbol that the market had
  when the piece was published. The direction is `buy` or `long`, or `sell` or `short`. Repeat it
  for each leg.
- `--window-hours` sets how long the baseline runs before publication and the report runs after it,
  168 hours by default.
- `--out` names the file to write, which must not exist yet. Without it, the report goes to standard
  output.
- `--archive-config <node config>` first puts back the segments that a trading server's local window
  removed from a log directory, as `engine replay` does.

The report applies the log's commands, but does not check the log's signatures or roots, which
`engine replay` does.

## `engine guest-inputs`

`engine guest-inputs` writes the inputs that the replay dispute's guest proves, for steps of a
published log. A step is one bounded unit of a command's work. Each input holds the step's witness,
the command and the lists the two sides post. Each input is written beside the statement that its
proof must make, which the command computes by running the guest's code natively.

These options set the inputs:

- `--log` names the log, as `engine carry` takes it.
- `--out` names the directory to write, which must be new or empty.
- `--at SEQ:UNIT` names a step by the command's sequence number and the step's index within the
  command. Repeat it for each step.
- `--each-kind` writes the first step of each kind of work instead, under protocol version V116
  and later.
- `--game` names the dispute game that the statements bind, the zero address by default.

Each statement binds the chain, the vault and the release that the checkpoint covering the step
names. Each input goes to `<seq>-<unit>-<kind>.input`, and its statement to the same name with
`.statement` added. [guest/README.md](../guest/README.md) describes how to run the guest on them.

## `engine exit-proof`

`engine exit-proof` builds, from a published log alone, the proofs and vault calls with which an
account claims its funds through the vault's exit. The log can be a directory, a trading server's
URL, or the archive's bucket alone.

A checkpoint's challenge window is the time after it is posted during which no withdrawal or claim
proven against its state root is paid. In that time, anyone can submit a proof of fault against the
checkpoint, and have it checked before the checkpoint can authorise any payment.

If the trading server stops posting checkpoints for long enough, anyone can start the exit. Each
account then registers its claim against the latest checkpoint whose challenge window has passed.
The vault pays the registered claims in proportion from the funds that it holds.

The house is the account that takes the other side of every trade. Distributions are the USDC that
the house owes its stakers and other recipients from its surplus. Clients' claims rank before
distributions. The checkpoint store is the vault's contract that keeps its checkpoints.

`--seq` names the exit's checkpoint. When the log is read from the archive's bucket, `--state-root`
names that checkpoint's root. After the exit starts, they are the vault's `exitSeq` and `exitRoot`.
Before the exit starts, they are the `seq` and `root` that the store's `latestPastWindow()` returns,
and that call must return `found` as true.

`--account` names the account whose proofs to build. In its place, `--house` builds the refunds of
the house's pending deposits, and `--deposit <id>` builds the refund of the vault's deposit at that
id.

## `engine admin`

`engine admin` signs the operator's administrative instructions, and submits them over TLS pinned to
the attested key. With `--ledger`, `engine admin` signs on a Ledger. `--ledger` works only in a
build with the `ledger` feature, and the release image is built without it. Without `--ledger`,
`engine admin` reads the key from `--key-file`, or else from the file that `OPERATOR_KEY_FILE`
names, or else from `OPERATOR_KEY`.

When the configuration names `operator.pq_public_key`, `engine admin` also signs with the operator's
ML-DSA-65 key. That key is in the passphrase-encrypted file that `--pq-key-file` or
`OPERATOR_PQ_KEY_FILE` names, which `engine admin pq-keygen` writes.

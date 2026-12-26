<!-- prose-check -->
# The `engine` command line

This page describes the options of each `engine` subcommand that need more than one line. The
[`engine-node` README](../crates/node/README.md) lists every subcommand, and
`engine <command> --help` lists each command's options. Configuration keys and commands call a
running trading server a node.

- [`engine run`](#engine-run)
- [`engine replay`](#engine-replay)
- [`engine carry`](#engine-carry)
- [`engine flow-report`](#engine-flow-report)
- [`engine exit-proof`](#engine-exit-proof)
- [`engine admin`](#engine-admin)

## `engine run`

`engine run` runs the trading server. It takes these options:

- `--new-key` seals new keys for a release that has none.
- `--predecessor <host:port>` takes the keys from the running release, once the vault makes this
  release current.
- `--standby` follows the current operator as a standby copy.
- `--frozen` rejects every client request. A trading server runs with it on its last starts before
  a move to a new vault carries its log's state into a new log. The new log's trading server runs
  with it until the public opening.

In a development build, `engine run` may read some secrets from environment variables. Each of these
configuration fields names an environment variable:

- `url_env`, for a webhook URL;
- `api_key_env`, for a vendor's API key;
- `key_pair`'s `key_id_env` and `secret_key_env`, for Alpaca's key ID and secret key.

A production build rejects these fields, and takes those values only as secrets delivered into the
enclave. The one exception is a standby, which runs outside any enclave.

Under load, an operator watches three latency histograms and a counter on the running server's
metrics listener. The Grafana dashboard in [`ops/grafana/`](../ops/grafana/) shows all four:

- `engine_price_to_stamp_seconds`, the time from a venue quote's receipt until the sequencer gives
  it a timestamp;
- `engine_api_request_seconds`, the time from the API admitting a signed request to its reply;
- `engine_stream_lag_seconds`, the time from a command's timestamp until its send to each stream
  subscriber;
- `engine_sequencer_busy_seconds_total`, which grows by the time that the sequencer's thread spends
  working, so that its rate is the share of the time that the thread is busy.

## `engine replay`

`engine replay` replays a published log, and checks every state root and checkpoint signature. A
replay applies each command again with this repository's code. `--log` names the log, in any of
these forms:

- a log directory, a downloaded archive or a single log file;
- the archive at a trading server's URL, which the replay downloads through the server and the
  bucket that the server redirects to;
- a log's place in the archive's bucket, which the replay reads from the bucket alone. It reads the
  bucket through the vault's checkpoint that `--seq` and `--state-root` name.

The enclave seals each command: it signs a chained digest of the command, its timestamp and its
events. A run is the longest stretch of consecutive commands, within one checkpoint interval, that
one signing key sealed. The replay checks every command's chained digest and every seal's form. It
checks in full the first and last seal of each run, and the last seal authenticates every command in
the run.

The output line after the list of checkpoint signing keys says how far the seals cover the log. The
main options are these, and `engine replay --help` lists every option:

- `--attestation` requires every checkpoint signing key to be a verified enclave. It requires each
  key's `pq` seals, under the ML-DSA key that its attestation names, to cover the log. Each
  attestation needs a `--release` manifest, and `--processor` names the processor's product line.
- `--signer` pins one signing key, and `--pq-key` names that key's ML-DSA key file.
- `--every-seal` checks every seal in full, on one thread per core, or on the number of threads that
  `--replay-workers` names.
- `--snapshots <dir>` replays a log directory in ranges, several at once, from a directory of daily
  snapshots. A trading server with `[daily_snapshots]` serves them at `/v1/archive/snapshots/`.
  `--jobs` sets how many ranges run at once.
- `--snapshots` also takes the server's URL. The replay then downloads each listed snapshot through
  the server and the bucket that the server redirects to.
- `--carry-source <log>` also checks a log whose genesis carried another log's state. It checks the
  carried state against the carry source's signed checkpoint.
- `--archive-config <node config>` first puts back into a log directory the segments that a trading
  server's local window removed from its host. It takes them from the bucket that the
  configuration's `[archive]` names. `--carry-source-archive-config` does the same for the carry
  source.
- `--micro-steps` runs every command again unit by unit, as a replay dispute dissects it. It prints
  each command's units and the most entries that one of its units read.
- `--witness`, beside `--micro-steps`, runs each unit again from a pruned witness, for protocol
  version V116 and later.

With `--snapshots`, each snapshot is checked against its checkpoint's signed root. With
`--custody-config` too, each snapshot's hybrid signature is checked against the vault's signer
epochs. Each range checks its seals as a whole replay does, against the keys that `--attestation`,
`--signer` and `--pq-key` name. With `--every-seal`, each range uses `--replay-workers` threads of
its own.

A replay dispute is the way to challenge a checkpoint whose root the published commands do not
produce. It narrows the disagreement to one command, and then to one unit of that command, a step
that a proof can check. With `--micro-steps`, the units of each command must together release the
events that the log holds for that command, and end at the command's digest in the log. The state at
each checkpoint must have that checkpoint's root.

A witness is the part of the state that a unit reads, proven against the state root. With
`--witness`, the witness holds the state of the accounts that an honest side of a dispute lists. It
is padded with accounts that do not change the result. Each unit run from it must reach the state
root and the continuation, the hash of what the command has kept so far, that the whole replay
reaches.

The witness replay skips the units that change custody state, and the units of an activation's
counting pass, and reports how many it skipped.

## `engine carry`

`engine carry` builds the carry file from a published log's checkpoint, and prints what it carries.
A move to a new vault starts a new log, whose genesis takes from the carry file each account's
MONKEY entitlement and every bug bounty award. The file also holds the source log's total amount
staked, which the new log mirrors again from the staking contract.

The command takes the log as a directory or as a trading server's URL. It takes `--archive-config`
as `engine replay` does.

## `engine flow-report`

`engine flow-report` measures how a research piece's trading ideas fared after publication. Each of
the piece's legs is a market and a side. The report collects the trades on those legs from the
piece's publication on, and compares them with the same legs' trades in the window before
publication, the baseline. It names no account.

The report measures each trade's markout, the move of the index from the trade's fill to a later
time, the horizon. Its horizons are 5 seconds, 1 hour and 1 day, as the toxicity score measures
fills. It clamps each markout to 1,000 basis points, hundredths of a percent, either way, as the
score does. A markout that the report cannot measure says why:

- the market could not trade at the horizon;
- the log ends before the horizon;
- for a trade before publication, the horizon ends after the piece was published, or a command at or
  after publication settles that horizon.

In the last case, that horizon's markout is left out of the baseline's mean for that horizon. The
trade's other horizons still count.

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

The report applies the log's commands, but does not check the log's signatures or roots, which
`engine replay` does.

## `engine exit-proof`

`engine exit-proof` builds, from a published log alone, the proofs and vault calls with which an
account recovers its funds through the vault's exit. The log can be a directory, a trading server's
URL, or the archive's bucket alone.

`--seq` names the exit's checkpoint: the vault's `exitSeq`, or, before the exit starts, the
checkpoint store's `latestPastWindow()`. With the archive's bucket, `--state-root` also names that
checkpoint's root, the vault's `exitRoot` or the store's `latestPastWindow()`.

## `engine admin`

`engine admin` signs the operator's administrative instructions, and submits them over TLS pinned to
the attested key. With `--ledger`, it signs on a Ledger. Without it, it reads the key from
`--key-file`, or else from the file that `OPERATOR_KEY_FILE` names, or else from `OPERATOR_KEY`.

When the configuration names `operator.pq_public_key`, `engine admin` also signs with the operator's
ML-DSA-65 key. That key is in the passphrase-encrypted file that `--pq-key-file` or
`OPERATOR_PQ_KEY_FILE` names, which `engine admin pq-keygen` writes.

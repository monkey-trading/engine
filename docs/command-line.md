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
- `--frozen` rejects every client request. It serves a log's last starts before a new log carries
  its state, and the new log's starts before its public opening.

Under load, an operator watches three latency histograms and a counter on the running server's
metrics listener. The Grafana dashboard in [`ops/grafana/`](../ops/grafana/) shows all four:

- `engine_price_to_stamp_seconds`, the time that a venue quote waits from its receipt to its stamp;
- `engine_api_request_seconds`, the time from the API admitting a signed request to its reply;
- `engine_stream_lag_seconds`, the time from a command's stamp to its send to each stream
  subscriber;
- `engine_sequencer_busy_seconds_total`, which grows by the time that the sequencer's thread spends
  working, so that its rate is the share of the time that the thread is busy.

## `engine replay`

`engine replay` replays a published log, and checks every state root and checkpoint signature. It
takes a log in any of these forms:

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
  [version list](../crates/core/src/protocol/versions.rs) names.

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

## `engine carry`

`engine carry` builds the carry file from a published log's checkpoint, and prints what it carries.
A new log's genesis takes from the file each account's MONKEY entitlement and every bug bounty
award. The file also holds the source's total staked, which the new log mirrors again from the
staking contract.

The command takes the log as a directory or as a trading server's URL. It takes `--archive-config`
as `engine replay` does.

## `engine flow-report`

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

## `engine exit-proof`

`engine exit-proof` builds, from a published log alone, the proofs and vault calls with which an
account recovers its funds through the vault's exit. The log can be a directory, a trading server's
URL, or the archive's bucket alone.

The command reads the bucket through the exit's checkpoint, which `--seq` and `--state-root` name.
They are the vault's `exitSeq` and `exitRoot`, or, before the exit starts, the checkpoint store's
`latestPastWindow()`.

## `engine admin`

`engine admin` signs the operator's administrative instructions, and submits them over TLS pinned to
the attested key. It signs with the operator's key in one of these ways:

- from a Ledger, with `--ledger`;
- from `--key-file`, from the file that `OPERATOR_KEY_FILE` names, or from `OPERATOR_KEY`.

When the configuration names `operator.pq_public_key`, `engine admin` also signs with the operator's
ML-DSA-65 key. That key is in the passphrase-encrypted file that `--pq-key-file` or
`OPERATOR_PQ_KEY_FILE` names, which `engine admin pq-keygen` writes.

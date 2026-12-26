<!-- prose-check -->
# Running a watcher

Use this runbook to run `engine watch`, to set up the watcher that the operator runs before the
public opening, or when one of its alerts fires. Commands, configuration keys and output call a
running trading server a node.

A watcher is a separate process, outside any enclave, that anyone can run. It holds none of the
operator's keys and sends no transaction. It follows the current operator's signed stream and the
public archive into its own copy of the log, and replays the copy.

The watcher checks every checkpoint that the vault accepts against the replay. It also checks every
log head that the `LogHeads` contract holds. A watcher that keeps running is how a false checkpoint
is noticed without anyone replaying the log by hand. Today it only pages. It proves nothing on chain
and starts no challenge.

- [What it checks](#what-it-checks)
- [What it costs and needs](#what-it-costs-and-needs)
- [Run one](#run-one)
- [The operator's watcher](#the-operators-watcher)
- [Alerts](#alerts)
- [What it does not check yet](#what-it-does-not-check-yet)

## What it checks

Each command in the log has a sequence number, `seq`, which the log and the alerts show.

- **Every checkpoint that the vault accepts.** The watcher reads the checkpoint store's
  `CheckpointPosted` events through three or more independent RPC providers, as a strict-majority
  quorum. It compares each posted root with the root that its own replay reaches at that `seq`.
  - Where the log holds a checkpoint entry for the `seq`, the watcher uses the entry's root. The
    replay has already checked that root against its state.
  - Where the log holds no checkpoint entry for the `seq`, the replay records the state root as it
    passes the `seq`.
- **Every field of each checkpoint.** The watcher also reads every field that the store holds for
  that checkpoint, and compares each with the log's checkpoint entry at the `seq`. The fields are
  the command prefix, the root over the prefix points, the timestamp, the inputs digest, the epoch,
  the assignment, the seal link and the signing key's address.
- **Every log head that `LogHeads` holds.** The posted head's cumulative command prefix must be the
  one that the copy holds after the command at its `seq`. A signed head that the operator's stream
  carries is checked in the same way. Every such head is kept in `<data_dir>/evidence/heads.jsonl`.
- **That the log is there.** A posting may name commands that the copy cannot get. The watcher then
  raises a Warning, once the copy holds every command that the operator has and the grace has
  passed.

The copy is the one that a standby builds. Each command carries the enclave's seal and extends the
copy's seal chain. Each checkpoint and typed withdrawal is signed by a key that the vault records.
Every entry is replayed before the copy accepts it.

If an operator's log stops extending the copy, the watcher raises `operator_log_rollback`. The copy
then accepts nothing more from that operator.

## What it costs and needs

- **A host apart from every trading server,** on another provider's network where it can be. A
  watcher on the operator's own host proves nothing to anyone else.
- **Three or more RPC providers** for the deployment's chain, independent of one another. Each must
  serve `eth_getLogs` and state at past blocks, as the trading server's `[custody.evm]` needs.
- **The providers' requests.** Each poll reads the quorum's identity, block, header, vault and
  `LogHeads`, which is about ten requests to each provider. The poll then reads the vault's events
  again from the last block that it settled, with one `eth_getLogs` and one header per
  `max_block_range` blocks.
- **The settled block** is the chain's finalized one, which on Arbitrum One trails the head by tens
  of minutes. At the default poll interval of 5 s, that is 10 to 25 requests to each provider a
  poll. That is on the order of 300,000 requests a day.
- **The providers' plans.** Size the plans for that load, or lengthen `poll_interval`. A provider
  that throttles the watcher raises `watch_chain_unreadable` once the quorum is lost. The first walk
  over a long history also reads 16 windows a poll.
- **Disk for the copy of the log.** The projected launch flow is about 87 commands a second, of 715
  to 800 bytes each. That is about 5.6 GB a day, and 170 GB over the 30 days that the trading server
  keeps. A watcher does not prune its copy.
- **A start that falls back to the archive's bucket** moves what a failed backfill fetched to
  `<data_dir>/copy.partial`. That directory may be deleted once the copy is open.
- **Memory and CPU for the replay.** The replay holds the whole engine state, as a trading server
  does. A recorded replay ran at about 6,300 commands a second on six threads
  ([Restart and recovery](restart-and-recovery.md)). The projected flow is 87 a second, so a watcher
  that has fallen behind catches up many times faster than the log grows.
- **Measuring the replay.** This command measures it on the launch book:

  ```shell
  REPLAY_BENCH_DIR=<dir> cargo test -p engine-node --lib sequencer::recovery_scale::watch_bench -- --ignored --nocapture
  ```

- **Time to start.** Every start replays the whole copy before it follows. A watcher with an empty
  data directory first fetches the archive's completed segments. At 6,300 commands a second, a
  month of launch flow takes about ten hours to replay.
- **Keep the data directory across restarts.** A restart then fetches only what the operator has
  added since. It walks the checkpoint store's `CheckpointPosted` events from the block that its
  progress file, `<data_dir>/state.json`, names, rather than from `custody.evm.start_block`.
- **No secrets** except the alert webhooks' URLs and any API keys in the providers' URLs, which the
  config writes out. Nothing in the data directory is a secret.

## Run one

1. Write the config. Start from [config/watch.toml](../../config/watch.toml), which describes every
   key. The deployment's own values go in `[custody]` (chain, vault, providers), `log_heads` and
   `[follow]`:

   ```toml
   [follow]
   operators = ["https://operator-a.example", "https://operator-b.example"]
   pq_key_id = "0x…"
   ```

   List every operator that may hold the keys. The watcher follows the first operator that serves
   the vault's signer, and tries the next at once when a stream fails.

   `pq_key_id` is the id of the ML-DSA-65 key that the operators' attestation names, which
   `engine verify-attestation` prints. After a promotion moves the vault's signer to a standby's
   key, the new key's id goes here.

2. Set the webhook URLs in the environment variables that `[alerts.critical]` and
   `[alerts.warning]` name. The watcher refuses to start without a Critical route.

3. Start it, and keep it running under a supervisor that restarts it:

   ```shell
   engine watch --config watch.toml
   ```

   The watcher logs `the copy is open` once its copy replays. It logs
   `the vault's checkpoint matches the replay` for each checkpoint that it checks. It serves
   `GET /metrics` on `[metrics].listen`, which a Prometheus rule can watch for the alert delivery
   counters.

4. Check that it is following. The copy's newest segment ends at a `seq` that trails the operator's
   by little:

   ```shell
   tail -n 1 $(ls <data_dir>/copy/[0-9]*.jsonl | tail -n 1) | jq .seq
   ```

**If it fails:** a watcher that exits at start names the key or file in its error. A config that
carries `danger_accept_invalid_certs` or `--allow-mock` is refused in a production build.

## The operator's watcher

The operator runs at least one watcher before the public opening
([Move to a new vault](vault-move.md#15-open-to-the-public)). The watcher runs on a host that is
apart from every trading server, with no key or secret of the trading servers on it.

Before the public opening, the operator also publishes the watcher's config, without the webhook
URLs, so that others can run the same one.

With no fault, a watcher has nothing to page. A watcher that is down therefore looks the same as a
watcher that is quiet. The host's monitoring must page when `engine watch` stops, or when its
`/metrics` stops answering.

## Alerts

[Alerts](alerts.md#log-watcher) lists each alert with its level. The log of the watcher carries the
fields named below.

### `watch_root_mismatch`

Critical. The vault accepted a checkpoint whose root the watcher's replay does not reach. The fields
name the `seq` and the `posted_root`. The message names the replay's root, or says that the copy
holds no checkpoint at that `seq`.

1. Check that the watcher is not the one that is wrong. Fetch the log again with
   `engine replay --log $OPERATOR`, where `$OPERATOR` is a trading server's public origin. That
   command verifies every checkpoint root and signature that the log holds. Compare its checkpoint
   at the `seq` with the watcher's.
2. Read the vault's accepted checkpoint, and compare it with the log's:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'checkpointRoots(uint64)(bytes32)' $SEQ --rpc-url $RPC
   ```

   The store's root may differ from the root in the log's checkpoint entry at that `seq`. The
   signer then posted a checkpoint that the log does not support, and the operator's key or enclave
   may be compromised.
3. **Treat it as an attack until shown otherwise.** Follow
   [Incident response](incident-response.md). The guardian can pause withdrawals
   (`pauseWithdrawals`) and retire the signer (`retireSigner`).

   A checkpoint may conflict with another signed artefact of its epoch. Anyone can then submit the
   two to the fault proof, which strikes the epoch and retires the signing key without the guardian.
   [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes what follows.

**Changes the live system.** Only the guardian's calls do, and the owner approves them.

A watcher may start after the operator has stopped, with nothing kept. It then reads the archive's
bucket alone (`follow.bucket`). It reads the log's ranges, and the tail of the newest checkpoint
that the vault accepted and that the bucket holds.

A checkpoint that a thief posts extends the vault's latest checkpoint. The commands that it covers
are therefore past every tail that the operator's own checkpoints name. A watcher that started after
the operator stopped, with nothing kept, raises `watch_log_missing` for the thief's checkpoint, not
`watch_root_mismatch`. That page is the one that an availability challenge acts on. It marks a
checkpoint over commands that nobody serves.

### `watch_checkpoint_mismatch`

Critical. The alert fires in two cases:

- A checkpoint that the checkpoint store holds differs from the checkpoint entry in the watcher's
  copy at its `seq`, in a field other than its root.
- The copy has read past a checkpoint's `seq`, and the log holds no v3 checkpoint there for one
  posted in the vault's current signer epoch.

A key of an ended epoch may have posted a checkpoint that has no entry, as a promotion leaves the
outgoing key's last checkpoint. That is logged at warning level, and pages nothing.

The alert names the `seq` and the `field`. The value of `field` says what differs:

- `prefix`, `seal link`, `points root` or `epoch`: that field of the checkpoint;
- `inputs`: the checkpoint's inputs digest;
- `stamp`: the checkpoint's timestamp;
- `turn`, `position`, `release` or `generation`: one part of the checkpoint's assignment;
- `signer`: the address of the key that signed the checkpoint;
- `entry`: the log holds no checkpoint for the posting;
- `record`: the watcher cannot compare the log's checkpoint entry, such as one that is not v3.

There are two possible causes. The enclave may have signed a checkpoint that commits to something
that the published log does not. Or the log may have been cut back and extended differently.

1. Check that the watcher is not the one that is wrong, as step 1 of `watch_root_mismatch` does.
2. Read every field that the store holds for the `seq`, and compare the named one with the log's
   entry:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'checkpointAt(uint64)(bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,address,uint64,uint16,uint64,uint64,uint64,uint64)' $SEQ --rpc-url $RPC
   ```

   The values print in this order: root, prefix, inputs, seal link, points, release, signer, epoch,
   position, timestamp, turn, generation, and the time that the store recorded the post.
3. Treat a difference as `watch_root_mismatch` does, with the same steps.

### `watch_head_mismatch`

Critical. A log head names a cumulative command prefix that the copy does not hold at its `seq`. The
head is one that `LogHeads` holds, or one that the operator's stream carried signed. `source` is
`log_heads` or `stream`.

The operator signed two histories at one `seq`, or its log was cut back and extended differently.
Follow `watch_root_mismatch`'s steps, and compare the head with the operator's published log
(`engine replay --log $OPERATOR`). A posted head whose ML-DSA half does not verify pages
`watch_head_forged` instead.

### `watch_head_forged`

Critical. `LogHeads` holds a head that the copy does not hold, either inside the copy or past its
tip. The head's ML-DSA half does not verify. The watcher reads that half from the log event that the
head's post emitted. It checks the half under the key that the copy's seals by the vault's signer
verify under.

The enclave's ECDSA key signed the head without its ML-DSA key. The ECDSA key is therefore exposed,
and the operator did not sign the head.

The trading server pages `log_head_pq_invalid` for the same head, and acts on nothing. Follow that
alert's steps for an exposed signing key. The page resolves once the contract holds another head.

### `watch_log_missing`

Warning. A posted checkpoint or head names commands that the copy cannot get. Either the copy
already holds every command that the operator has said that it has, or no operator or bucket serves
any more commands.
The message names the missing range, and `kind` says whether a checkpoint or a head names it. The
operator published a checkpoint over commands that it does not serve.

1. Ask the operator's archive for the range:

   ```shell
   curl -s $OPERATOR/v1/archive/manifest.jsonl | jq -c --argjson from $FROM 'select(.last_seq >= $from)'
   ```

2. If the operator serves it, the watcher's follow is failing. Look for `watch_follow_failed`.
3. If the operator does not, tell the owner. A checkpoint over commands that nobody can read cannot
   be replayed. A later part of the watchers' design strikes out such a checkpoint.

### `watch_replay_refused`

Critical. The replay refused an entry that the operator sealed, so the log does not replay to its
own state. The watcher stops following.

The message gives the replay's reason. `engine replay --log $OPERATOR` shows the same refusal
outside the watcher. A log that does not replay is the same fault as a false checkpoint. Follow
`watch_root_mismatch`'s steps 2 and 3. The watcher keeps paging until it is restarted.

### `watch_follow_failed`

Warning. No listed operator has served the stream for three polls and a whole round of the list. The
watcher tries each operator in `follow.operators` in turn. Check these:

- that the operator's API answers (`curl $OPERATOR/v1/health`);
- that its attestation names the configured `pq_key_id`;
- that the vault's signer is the enclave that it serves
  (`cast call $VAULT 'checkpointSigner()(address)'`).

The alert resolves when a poll follows again. For a turn's member that has not received the keys
yet, it clears once the member serves.

If `follow.bucket` is set, a copy that trails the vault's checkpoints meanwhile catches up from the
archive's bucket. It catches up through the newest checkpoint up to which the bucket holds the log.

### `watch_chain_unreadable`

Critical. The custody providers have given no strict-majority answer for longer than `log_grace`, so
nothing that the vault posts is being checked. Follow
[Feed and custody failures](feed-and-custody-failures.md).

### `watch_head_unchecked`

Warning. A poll read a head from `LogHeads` at a `seq` that the copy had already passed by more than
65,536 commands. The copy retains the links of only that many commands, so the head's link cannot be
compared.

The head that the contract holds when the watcher starts is kept through the start's replay, and
compared. The alert clears when the contract holds a newer head. If it does not clear, compare the
head by hand with `engine replay --log $OPERATOR`.

### `watch_evidence_failed`

Warning. A signed head that the stream carried could not be written to
`<data_dir>/evidence/heads.jsonl`. It stays queued and is written at the next poll, and the alert
resolves when it is.

A write may fail part way and not be able to be cut back. It then leaves a partial line. The partial
line is kept as a line of its own, and no head is written onto it. Check the data volume's free
space and permissions.

### `watch_stopped`

Critical. The watcher stopped, so the vault is no longer watched. The message gives the cause. Start
it again. If it stops at once, read its error.

### Alerts of the copy

The copy is a standby's copy. Its refusals are therefore a standby's alerts:

- `operator_log_rollback`, Critical, when the operator's log no longer extends the copy;
- `standby_backfill_refused`, Critical, when the archive's segments do not replay.

Follow [Running as a standby](standby.md) for both. The copy's directory is the watcher's
`<data_dir>/copy`.

The copy's custody quorum raises the trading server's alerts: `custody_rpc_quorum_lost` and the
provider alerts, under [Feed and custody failures](feed-and-custody-failures.md).

After a promotion, the current operator's log may lack the last commands that the watcher took from
the failed operator's stream. That happens if no member received them. Every poll then refuses the
successor's stream as a rollback. The checkpoints that the successor signs over the missing range
show `Gone` or another root.

A watcher does not rebuild its copy by itself, as a member does. Stop it, and move `<data_dir>/copy`
aside, which keeps what it took as evidence. Then start it again. It rebuilds the copy from the
successor's archive.

## What it does not check yet

This watcher is the first of the paid watchers' parts. It does not:

- prove or challenge anything on chain, or send a transaction;
- recompute prices from public sources, or check the counters of the mirrored events;
- hold a signed answer or stream frame as evidence, only the signed heads;
- check a head older than the latest that `LogHeads` holds;
- check a head that the copy has passed by more than 65,536 commands, which it no longer retains.

A watcher can be wrong in one direction only: it can miss a fault. It never makes one up, since each
page names the posted value and the copy's value at one `seq`.

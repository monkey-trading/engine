# Running a watcher

Use this runbook to run `engine watch`, to set up the watcher that the operator runs before the
public opening, or when one of its alerts fires. Commands, configuration keys and output call a
running trading server a node.

A watcher is a separate process, outside any enclave, that anyone can run. It holds none of the
operator's keys and sends no transaction. It follows the operator in effect's signed stream and the
public archive into its own copy of the log, replays the copy, and checks every checkpoint the vault
accepts, and every log head the `LogHeads` contract holds, against the replay. A watcher that keeps
running is how a false checkpoint is noticed without anyone replaying the log by hand. Today it only
pages: it proves nothing on chain and starts no challenge.

- [What it checks](#what-it-checks)
- [What it costs and needs](#what-it-costs-and-needs)
- [Run one](#run-one)
- [The operator's watcher](#the-operators-watcher)
- [Alerts](#alerts)
- [What it does not check yet](#what-it-does-not-check-yet)

## What it checks

- **Every checkpoint the vault accepts.** The watcher reads the checkpoint store's `CheckpointPosted` events
  through three or more independent RPC providers, as a strict-majority quorum, and compares each
  posted root with the root its own replay reaches at that seq. A seq that the log holds a checkpoint
  entry for gives the entry's root, which the replay has already checked against its state. For a seq
  that the log holds no checkpoint entry for, the replay takes the state root as it passes the seq.
  It also reads every field the store holds for that checkpoint, and compares each with the log's
  checkpoint entry at the seq: the command prefix, the root over the prefix points, the stamp, the inputs
  digest, the epoch, the assignment and the seal link.
- **Every log head `LogHeads` holds.** The posted head's cumulative command prefix must be the one
  the copy holds after the command at its seq. A signed head that the operator's stream carries is
  checked the same way, and every one is kept in `<data_dir>/evidence/heads.jsonl`.
- **That the log is there.** A posting that names commands the copy cannot get raises a Warning once
  the copy holds every command the operator has, and the grace has passed.

The copy is the one a standby builds: each command carries the enclave's seal and extends the copy's
seal chain, each checkpoint and typed withdrawal is signed by a key the vault records, and every entry
is replayed before the copy takes it. An operator whose log stops extending the copy raises
`operator_log_rollback`, and the copy takes nothing more from it.

## What it costs and needs

- **A host apart from every trading server,** on another provider's network where it can be. A watcher
  on the operator's own host proves nothing to anyone else.
- **Three or more RPC providers** for the deployment's chain, independent of one another, which serve
  `eth_getLogs` and state at past blocks, as the node's `[custody.evm]` needs. Each poll makes the quorum's
  identity, block, header, vault and `LogHeads` reads (about ten requests to each provider), and then reads
  the vault's events again from the last block it settled, one `eth_getLogs` and header per `max_block_range`
  blocks. The settled block is the chain's finalized one, which on Arbitrum One trails the head by tens of
  minutes: at the default 5 s poll that is 10 to 25 requests to each provider a poll, on the order of 300,000 a
  day. Size the providers' plans for that, or lengthen `poll_interval`; a provider that throttles the watcher
  raises `watch_chain_unreadable` once the quorum is lost. The first walk over a long history also reads
  16 windows a poll.
- **Disk for the copy of the log.** At the projected launch flow, about 87 commands a second of 715 to
  800 bytes, that is about 5.6 GB a day and 170 GB over the 30 days the node keeps. A watcher does not
  prune its copy. A start that falls back to the archive's bucket moves what a failed backfill fetched to
  `<data_dir>/copy.partial`, which may be deleted once the copy is open.
- **Memory and CPU for the replay.** The replay holds the whole engine state, as a node does. A
  recorded replay ran at about 6,300 commands a second on six threads
  ([Restart and recovery](restart-and-recovery.md)), against a projected 87 a second, so a watcher
  that has fallen behind catches up many times faster than the log grows. `REPLAY_BENCH_DIR=<dir> cargo test -p
  engine-node --lib sequencer::recovery_scale::watch_bench -- --ignored --nocapture` measures it on the
  launch book.
- **Time to start.** Every start replays the whole copy before it follows, and a watcher with an empty
  data directory first fetches the archive's completed segments. At 6,300 commands a second, a month
  of launch flow takes about ten hours to replay. Keep the data directory across restarts, so that a
  restart fetches only what the operator has added since, and walks the checkpoint store's `CheckpointPosted`
  events from the block its progress file `<data_dir>/state.json` names rather than from
  `custody.evm.start_block`.
- **No secrets** except the alert webhooks' URLs and any API keys in the providers' URLs, which the
  config writes out. Nothing in the data directory is a secret.

## Run one

1. Write the config. Start from [config/watch.toml](../../config/watch.toml), which describes every key.
   The deployment's own values go in `[custody]` (chain, vault, providers), `log_heads` and
   `[follow]`:

   ```toml
   [follow]
   operators = ["https://operator-a.example", "https://operator-b.example"]
   pq_key_id = "0x…"
   ```

   List every operator that may hold the keys. The watcher follows the first that serves the vault's
   signer, and tries the next at once when a stream fails. `pq_key_id` is the id of the
   ML-DSA-65 key the operators' attestation names, which `engine verify-attestation` prints. After a
   promotion moves the vault's signer to a standby's key, the new key's id goes here.

2. Set the webhook URLs in the environment variables that `[alerts.critical]` and `[alerts.warning]`
   name. The watcher refuses to start without a Critical route.

3. Start it, and keep it running under a supervisor that restarts it:

   ```shell
   engine watch --config watch.toml
   ```

   The watcher logs `the copy is open` once its copy replays, and `the vault's checkpoint matches the
   replay` for each checkpoint it checks. It serves `GET /metrics` on `[metrics].listen`, which a
   Prometheus rule can watch for the alert delivery counters.

4. Check that it is following. The copy's newest segment ends at a seq that trails the operator's by little:

   ```shell
   tail -n 1 $(ls <data_dir>/copy/[0-9]*.jsonl | tail -n 1) | jq .seq
   ```

**If it fails:** a watcher that exits at start names the key or file in its error. A config that
carries `danger_accept_invalid_certs` or `--allow-mock` is refused in a production build.

## The operator's watcher

Before the public opening ([Move to a new vault](vault-move.md#15-open-to-the-public)), the operator
runs at least one watcher on a host that is apart from every trading server, with no key or secret of
the trading servers on it, and publishes its config, minus the webhook URLs, so that others can run
the same one. With no fault there is nothing for a watcher to page, so a watcher that is down looks
the same as a watcher that is quiet: the host's monitoring must page when `engine watch` stops or
its `/metrics` stops answering.

## Alerts

[Alerts](alerts.md#log-watcher) lists each alert with its level. The log of the watcher carries the
fields named below.

### `watch_root_mismatch`

Critical. The vault accepted a checkpoint whose root the watcher's replay does not reach. The fields
name the `seq` and the `posted_root`; the message names the replay's root, or says that the copy holds
no checkpoint at that seq.

1. Check that the watcher is not the one that is wrong. Fetch the log again with
   `engine replay --log $OPERATOR` (a node's public origin), which verifies every checkpoint root and
   signature the log holds, and compare its checkpoint at the seq with the watcher's.
2. Read the vault's accepted checkpoint and compare it with the log's:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'checkpointRoots(uint64)(bytes32)' $SEQ --rpc-url $RPC
   ```

   If the store's root differs from the root in the log's checkpoint entry at that seq, the signer
   posted a checkpoint the log does not support: the operator's key or enclave may be compromised.
3. **Treat it as an attack until shown otherwise.** Follow [Incident response](incident-response.md):
   the guardian can pause withdrawals (`pauseWithdrawals`) and retire the signer (`retireSigner`). When a
   checkpoint and another signed artefact of its epoch conflict, anyone can submit them to the fault proof,
   which strikes the epoch and retires the signer without the guardian, as
   [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes.

**Changes the live system.** Only the guardian's calls do, and the owner approves them.

A watcher that starts after the operator has stopped, with nothing kept, reads the archive's bucket alone
(`follow.bucket`): the log's ranges and the tail of the newest checkpoint the vault accepted that the bucket
holds. A checkpoint a thief posts extends the vault's latest, so the commands it sits over are past every tail the
operator's own checkpoints name, and such a watcher raises `watch_log_missing` for it, not this alert. That page
is the one an availability challenge acts on: a checkpoint over commands nobody serves.

### `watch_checkpoint_mismatch`

Critical. A checkpoint that the checkpoint store holds differs, in a field other than its root, from the
checkpoint entry the watcher's copy holds at its seq, or the copy has read past that seq and the log holds no
v3 checkpoint there for one posted in the vault's current signer epoch. One an ended epoch's key posted with
no entry, as a promotion leaves the outgoing key's last checkpoint, is logged at warning level and pages
nothing. The fields name the `seq` and the `field`: the prefix, points root, stamp, inputs digest,
epoch, assignment or seal link, or `entry` for a posting the log holds no checkpoint for. The enclave signed a
checkpoint that commits to something the published log does not, or the log was cut back and extended
differently.

1. Check that the watcher is not the one that is wrong, as step 1 of `watch_root_mismatch` does.
2. Read every field the store holds for the seq and compare the named one with the log's entry:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'checkpointAt(uint64)(bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,address,uint64,uint16,uint64,uint64,uint64,uint64)' $SEQ --rpc-url $RPC
   ```

   The values print in the order root, prefix, inputs, seal link, points, release, signer, epoch,
   position, stamp, turn, generation and the time the store recorded the post.
3. Treat a difference as `watch_root_mismatch` does, with the same steps.

### `watch_head_mismatch`

Critical. A log head that `LogHeads` holds, or that the operator's stream carried signed, names a
cumulative command prefix that the copy does not hold at its seq. `source` is `log_heads` or `stream`.
The operator signed two histories at one seq, or its log was cut back and extended differently. Follow
`watch_root_mismatch`'s steps, and compare the head with the operator's published log
(`engine replay --log $OPERATOR`). A posted head whose ML-DSA half does not verify pages `watch_head_forged` instead.

### `watch_head_forged`

Critical. `LogHeads` holds a head the copy does not hold, inside the copy or past its tip, whose ML-DSA half, read
from the log its post emitted, does not verify under the key the copy's seals by the vault's signer verify under.
The enclave's ECDSA key signed the head without its ML-DSA key: the ECDSA key is exposed, and the operator did not
sign the head. The trading server pages `log_head_pq_invalid` for the same head and acts on nothing; follow that
alert's steps for an exposed signing key. The page resolves once the contract holds another head.

### `watch_log_missing`

Warning. A posted checkpoint or head names commands that the copy cannot get, though it holds every
command the operator has said it has, or no operator or bucket serves any more. The message names the missing range, and `kind` says whether a
checkpoint or a head names it. The operator published a checkpoint over commands it does not serve.

1. Ask the operator's archive for the range:

   ```shell
   curl -s $OPERATOR/v1/archive/manifest.jsonl | jq -c --argjson from $FROM 'select(.last_seq >= $from)'
   ```

2. If the operator serves it, the watcher's follow is failing: look for `watch_follow_failed`.
3. If the operator does not, tell the owner. A checkpoint over commands nobody can read cannot be
   replayed, which is what a later part of the watchers' design strikes.

### `watch_replay_refused`

Critical. The replay refused an entry that the operator sealed, so the log does not replay to its own
state; the watcher stops following. The message gives the replay's reason, and `engine replay --log
$OPERATOR` shows the same refusal outside the watcher. A log that does not replay is the same fault as
a false checkpoint: follow `watch_root_mismatch`'s steps 2 and 3. The watcher keeps paging until it is
restarted.

### `watch_follow_failed`

Warning. No listed operator has served the stream for three polls and a whole round of the list. It tries each
operator in `follow.operators` in turn. Check that the operator's API answers (`curl $OPERATOR/v1/health`), that its
attestation names the configured `pq_key_id`, and that the vault's signer is the enclave it serves
(`cast call $VAULT 'checkpointSigner()(address)'`). The alert resolves when a poll follows again. For a
turn's member that has not taken the keys yet, it clears once the member serves. Meanwhile, with `follow.bucket`
set, a copy that trails the vault's checkpoints catches up from the archive's bucket, through the newest checkpoint
the bucket holds the log through.

### `watch_chain_unreadable`

Critical. The custody providers have given no strict-majority answer for longer than `log_grace`, so
nothing the vault posts is being checked. Follow [Feed and custody failures](feed-and-custody-failures.md).

### `watch_head_unchecked`

Warning. A poll read a head from `LogHeads` at a seq the copy had already passed by more than the 65,536 commands
whose links it retains, so its link cannot be compared; the head the contract holds when the watcher starts is kept
through the start's replay and compared. It clears when the contract holds a newer head. Compare the head by hand with
`engine replay --log $OPERATOR` if it does not clear.

### `watch_evidence_failed`

Warning. A signed head the stream carried could not be written to `<data_dir>/evidence/heads.jsonl`. It stays queued
and is written at the next poll, and the alert resolves when it is. A write that fails part way and cannot be cut
back leaves a partial line, kept as a line of its own, which no head is written onto. Check the data volume's free
space and permissions.

### `watch_stopped`

Critical. The watcher stopped, so the vault is no longer watched. The message gives the cause. Start it
again; if it stops at once, read its error.

### Alerts of the copy

The copy is a standby's, so its refusals are a standby's alerts, and its custody quorum's are the node's
(`custody_rpc_quorum_lost` and the provider alerts, under [Feed and custody failures](feed-and-custody-failures.md)):
`operator_log_rollback`, Critical,
when the operator's log no longer extends the copy; and `standby_backfill_refused`, Critical, when the
archive's segments do not replay. Follow [Running as a standby](standby.md) for both; the copy's
directory is the watcher's `<data_dir>/copy`.

After a promotion, the operator in effect's log may lack the last commands the watcher took from the failed
operator's stream, if no member received them. Every poll then refuses the successor's stream as a rollback, and
the checkpoints the successor signs over the missing range show `Gone` or another root. A watcher does not rebuild
its copy by itself, as a member does. Stop it, move `<data_dir>/copy` aside, which keeps what it took as evidence,
and start it again: it rebuilds the copy from the successor's archive.

## What it does not check yet

This watcher is the first of the paid watchers' parts. It does not:

- prove or challenge anything on chain, or send a transaction;
- recompute prices from public sources, or check the counters of the mirrored events;
- hold a signed answer or stream frame as evidence, only the signed heads;
- check a head older than the latest `LogHeads` holds, or one the copy has passed by more than
  65,536 commands, which it no longer retains.

A watcher can be wrong in one direction only: it can miss a fault. It never makes one up, since each
page names the posted value and the copy's value at one seq.

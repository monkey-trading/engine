# Running a watcher

Use this runbook to run `engine watch`, to set up the watcher that the operator runs before the
public opening, or when one of its alerts fires. Commands, configuration keys and output call a
running trading server a node.

A watcher is a separate process, outside any enclave, that anyone can run. It holds none of the
operator's keys. It follows the operator in effect's signed stream and the public archive into its
own copy of the log, replays the copy, and checks every checkpoint the vault accepts, and every log
head the `LogHeads` contract holds, against the replay. A watcher that keeps running is how a false
checkpoint is noticed without anyone replaying the log by hand.

A watcher can also be configured to prove what it finds. It then holds the key of an account of its
own. When it holds two signed records of one signing key that cannot both be true, it submits them
on chain. The proof strikes the false checkpoints and pauses withdrawals. It can also pay a reward
to a recipient that the watcher's config names.

- [What it checks](#what-it-checks)
- [What it costs and needs](#what-it-costs-and-needs)
- [Run one](#run-one)
- [Prove what it finds](#prove-what-it-finds)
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
  config writes out. A watcher that proves also holds its submitting account's key file, which
  [Prove what it finds](#prove-what-it-finds) describes. Nothing in the data directory is a secret.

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

## Prove what it finds

A watcher with a `[prove]` section in its config submits proofs to the deployment's `FaultProof`
contract. A proof is a pair of signed records that cannot both be true, from one signer epoch. A
signer epoch is the span during which one signing key is the vault's signer.

When the contract accepts a proof, it strikes the epoch's checkpoints that are still inside their
challenge window. It can also retire the vault's signer and pause withdrawals and distribution
claims. It does so when the signing key is still the vault's signer. It also does so when the proof
struck a checkpoint.

### What it proves

The watcher holds these signed records:

- the checkpoints that the vault accepted, read from the transactions that posted them;
- the log heads that `LogHeads` holds, read the same way, and the signed heads that the operator's
  stream carried, all kept in `<data_dir>/evidence/heads.jsonl`;
- the checkpoint entries and command seals in its copy of the log.

Two records conflict when they share a signer epoch and a sequence number, `seq`, but name a
different state root, command prefix or seal link. The watcher compares the records it holds at
each `seq` that a page names, such as `watch_root_mismatch`. It also compares the records at the
`seq` of each signed head it keeps. It compares them with each other at once, and with its copy of
the log once the copy has reached that `seq`.

A command seal carries an ECDSA signature alone. Every other record carries both an ECDSA
signature and an ML-DSA-65 signature. Only a pair in which both records carry both signatures can
pay a reward, so the watcher prefers such a pair. A pair that holds a seal still strikes the epoch
and pauses withdrawals, so the watcher submits it when it has nothing better.

The watcher reads a posted checkpoint's or log head's signed form from the input of the transaction
that posted it. It takes that form only when both signatures verify as `FaultProof` verifies them.
The ECDSA signature must recover the epoch's signing key. The vault's ML-DSA-65 verifier must accept
the ML-DSA-65 signature. The watcher asks the verifier through a majority of its custody providers.

A checkpoint posted through another contract carries its signed form only inside the transaction.
The watcher reads it from a provider's call trace, `debug_traceTransaction`, so at least one of its
custody providers should offer traces. If none does, the watcher pages `watch_proof_failed` for it.

### How a proof is submitted

1. The watcher sends a commitment to the proof and its recipient, `FaultProof.commit`. The
   commitment is a hash that names neither record, so its transaction reveals nothing to copy.
2. Once a majority of the custody providers show the commitment in a block they agree on, the
   watcher sends the proof, `FaultProof.strike`, which lands in a later block. Anyone who copies the
   proof once it appears commits too late to take its reward.

   `FaultProof` pays only a strike whose block number is later than its commitment's. On Arbitrum,
   a contract reads the number of the Ethereum block it follows, so the watcher waits about 12
   seconds after the commitment lands.
3. When a majority of the providers show the epoch struck, the watcher pages
   `watch_proof_submitted` with the strike's transaction. It takes a receipt only when a majority of
   its providers show the same one.

The watcher reads what each transaction did from the chain, through a majority of its providers. It
never acts on one provider's receipt. It keeps a strike's proof until the strike's block is final.
If a reorganisation of the chain undoes the strike or its claim, the watcher commits and strikes
again. It passes over a pair that an earlier proof leaves nothing to do only once that proof is
final.

A pair that holds a seal pays nothing, so the watcher sends its strike at once, with no commitment.
Before it sends a strike, the watcher simulates it. It does not send a strike that would revert. It
tries the epoch's next conflicting pair instead, and the same pair again 30 seconds later. An epoch
that an earlier proof has struck is proven again only by a pair that can claim a reward that no
proof has claimed yet.

The watcher keeps each transaction in `<data_dir>/proofs.json` before it sends it, so a restart
finds the transaction on chain or sends the same signed bytes again. Each transaction's fee cap is
twice the gas price plus the priority fee that a majority of the providers agree on.

A transaction that has not landed is sent again every 30 seconds. After five minutes, the watcher
signs it again at the same nonce, with fees an eighth higher or at the chain's current fees if those
are higher. It never signs fees that the account's balance cannot pay. It pages `watch_proof_failed`
if the transaction is a commitment or a strike.

### What a reward pays

A reward is the whole self-bond, in MONKEY, of the rotation member whose turn the two records name.
The first proof of an epoch that claims the reward slashes that bond into the `FaultProof` contract.
The reward goes to the recipient of the earliest commitment among the proofs that name that member.
A strike whose commitment is earlier than that of the proof holding the reward takes the reward
over, if it lands before the reward can be paid out.

The contract holds the reward for one challenge window, 60 minutes in production. The watcher then
calls `FaultProof.settle`, which pays the recipient, and logs that the reward is paid. It keeps the
reward until a final block shows it paid, and settles it again if a reorganisation undoes the
payment. If the settlement fails, the watcher logs a warning and tries again 30 seconds later. The
reward stays in the contract until someone settles it, so a failed settlement does not page.

A proof pays nothing in these cases:

- the pair holds a command seal, or neither record names a turn;
- the records name no member that held a turn while that signing key was the vault's signer;
- the member has no self-bond. The first operator is installed with none;
- the member's self-bond could not be slashed;
- another proof's commitment is earlier.

### Set it up

1. Create an account for the watcher alone. As the watcher's user, write its private key in hex to
   a file that only that user can read, and print its address:

   ```shell
   umask 077
   cast wallet new --json > watcher.json
   jq -r '(.data // .)[0].private_key' watcher.json > watcher.key
   jq -r '(.data // .)[0].address' watcher.json
   test -s watcher.key && rm watcher.json
   ```

   The key never appears on a command line, where other users of the host could read it. If
   `watcher.key` is empty, the commands keep `watcher.json`. Read the key from that file by hand.

   **Never use an operator's key or a trading server's key here.** The watcher refuses to start
   with a key that the vault records as a signer, or that the registry names as the operator's admin
   key.

2. Fund the account with ETH on the deployment's chain, and check its balance:

   ```shell
   cast balance <address> --ether --rpc-url $RPC
   ```

   `<address>` is the address that step 1 printed. A proof that pays takes a commitment of about
   46,000 gas and a strike of about 4.2 million gas, and collecting its reward takes about 83,000
   gas. On Arbitrum each also pays a charge for its data on Ethereum.

   A provider takes a transaction only while the account holds its gas limit at its fee cap, and a
   strike's gas limit is at least 15 million. Fund the account for at least two strikes at that
   limit, at twice the chain's usual gas price.

3. Add the `[prove]` section to the config:

   ```toml
   [prove]
   fault_proof = "0x…"
   key_file = "/etc/engine-watch/watcher.key"
   recipient = "0x…"
   min_balance = "0.05"
   ```

   `fault_proof` is the deployment's `FaultProof` contract, which the vault names as a dispute
   contract. `recipient` is the address that rewards are paid to, which needs no key on the
   watcher's host. `min_balance` is in ETH. Below it, the watcher warns with `watch_balance_low`.

4. Restart the watcher. It logs `the watcher proves what it finds`, with the account and the
   recipient.

Keep `<data_dir>/proofs.json` across restarts, with the rest of the data directory. The file names
the account that signed the transactions it keeps. While it keeps any, the watcher refuses to start
with another key file, because it cannot tell whether that account's transactions will land.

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
   checkpoint and another signed record of its epoch conflict, a watcher configured to prove submits them
   to the fault proof itself and pages `watch_proof_submitted`. Anyone else can submit the same records.
   The strike retires the signer without the guardian, as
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

### `watch_proof_submitted`

Critical. A proof that the watcher submitted landed on chain. The fields name the signer `epoch`,
the `seq` and the strike's `transaction`. The message says whether the proof claimed the epoch's
reward, and why not when it did not. It also says what the strike did: how many checkpoints it
struck, and whether it retired the vault's signer and paused withdrawals and distribution claims.

1. Read the strike's events, `EquivocationProven` and `CheckpointsStruck`:

   ```shell
   cast receipt <transaction> --rpc-url $RPC
   ```

   `<transaction>` is the alert's `transaction` field.
2. Follow [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck).
3. If the proof claimed the reward, the watcher collects it once the challenge window has passed,
   and logs that the reward is paid. Keep the watcher running until then.

### `watch_proof_failed`

Critical. The watcher holds a conflict for the signer `epoch` but has not proven it. The message
gives one of these reasons:

- the strike would revert, and the message names the contract's error;
- every provider refused a transaction;
- a commitment or a strike used its nonce but did not take effect;
- a transaction waited five minutes behind an unused lower nonce, which a reorganisation can leave.
  The watcher keeps that transaction and does its work again at a free nonce;
- a commitment or a strike has not landed for five minutes;
- a reorganisation of the chain undid a strike;
- a read through the custody providers failed, for example because no majority agreed;
- a posted checkpoint's signed form could not be read.

Until a proof lands, withdrawals proven against the false checkpoint pay once its challenge window
has passed.

1. Read the reason. `NotDisputeContract(address)` means that the vault does not name the configured
   `fault_proof` as a dispute contract, so check `prove.fault_proof`. A transaction that is refused
   or has not landed may lack ETH for gas, so check `watch_balance_low`.
2. The watcher tries again every 30 seconds. The alert resolves when a proof of the epoch lands.
3. **Treat the conflict as an attack until a proof lands.** Follow step 3 of
   `watch_root_mismatch`, where the guardian can pause withdrawals.

A proof that an earlier proof of the same epoch has left nothing to do is dropped. The alert
resolves then too.

### `watch_balance_low`

Warning. The watcher's submitting account holds less ETH than `prove.min_balance`, so the watcher may
not be able to pay for a proof. The alert names the `account`. Fund it as step 2 of
[Set it up](#set-it-up) describes. While the balance is low the watcher reads it at every poll, so the
alert resolves at the first poll after the account is funded.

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

- challenge a checkpoint on chain: it proves only two signed records that conflict, not commands
  nobody serves, false inputs, false prices or a false state root over the true history;
- recompute prices from public sources, or check the counters of the mirrored events;
- hold a signed answer or stream frame as evidence, only the signed heads;
- check a head older than the latest `LogHeads` holds, or one the copy has passed by more than
  65,536 commands, which it no longer retains.

A watcher can be wrong in one direction only: it can miss a fault. It never makes one up, since each
page names the posted value and the copy's value at one seq.

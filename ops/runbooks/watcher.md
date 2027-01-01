<!-- prose-check -->
# Running a watcher

Use this runbook to run `engine watch`, to set up the watcher that the operator runs before the
public opening, or when one of its alerts fires. Commands, configuration keys and output call a
running trading server a node.

A watcher is a separate process, outside any enclave, that anyone can run. It holds none of the
operator's keys. It follows the current operator's signed stream and the public archive into its
own copy of the log, and replays the copy.

The watcher checks every checkpoint that the vault accepts against the replay. It also checks every
log head that the `LogHeads` contract holds. A watcher that keeps running is how a false checkpoint
is noticed without anyone replaying the log by hand.

With the deployment's input proof in its config, the watcher also checks each checkpoint's input
counters against the contracts that emitted the events. With `[availability]`, it also reads back
every range of the log that is published on chain, and holds its copy to it.

A watcher can also be configured to prove what it finds. It then holds the key of an account of its
own. When it holds two signed records of one signing key that cannot both be true, it submits them
on chain. It also submits each checkpoint whose input counters the contracts contradict. The proof
strikes the false checkpoints, and it can pause withdrawals. It can also pay a reward to a recipient
that the watcher's config names.

With `[availability.challenger]`, the watcher also challenges a range that the operator has not
served, from another account of its own. That account's transactions approve a challenge's bond,
challenge the range, and strike or close the watcher's own challenge once that challenge can no
longer be answered.

With `[availability.responder]`, the watcher also answers challenges from its copy, from another
account of its own. It publishes a challenged range that its copy holds once a third of the deadline
has passed with the range still unpublished.

A MONKEY staker can run `engine vote` beside the watcher, from the same config's `[vote]` section. It
votes the staker's stake in price challenges, judging each challenged quote from the watcher's copy
and the venue's published history.

With `[dispute]`, the watcher also challenges a checkpoint whose root its replay does not reach, on
the replay dispute game. It does so from another account of its own, and plays the game from its
copy of the log.

- [What it checks](#what-it-checks)
- [Input counters](#input-counters)
- [What it costs and needs](#what-it-costs-and-needs)
- [Run one](#run-one)
- [Prove what it finds](#prove-what-it-finds)
- [The operator's watcher](#the-operators-watcher)
- [Availability challenges](#availability-challenges)
- [Price challenges](#price-challenges)
- [Quote checks](#quote-checks)
- [Appeals](#appeals)
- [Replay disputes](#replay-disputes)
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
- **That the log is there.** A posting may name commands that the copy cannot get, or that the copy
  receives too slowly to hold in time for a challenge. The watcher then raises a Warning, as
  [`watch_log_missing`](#watch_log_missing) describes.
- **Each checkpoint's input counters,** when the config names `input_proof`. See
  [Input counters](#input-counters).

The copy is the one that a standby builds. Each command carries the enclave's seal and extends the
copy's seal chain. Each checkpoint and typed withdrawal is signed by a key that the vault records.
Every entry is replayed before the copy accepts it.

If an operator's log stops extending the copy, the watcher raises `operator_log_rollback`. The copy
then accepts nothing more from that operator.

## Input counters

The contract that emits each event the trading server takes from the chain counts that event. The
engine counts it too. Each checkpoint commits the engine's counts in its inputs digest.
[Input counters](../../docs/security-model.md#input-counters) describes the counts, and the
`InputProof` contract that strikes a checkpoint whose counts a contract contradicts.

With `input_proof` in its config, the watcher judges each checkpoint that the vault accepts once its
copy has passed the checkpoint's `seq`. It skips a checkpoint whose stored inputs digest differs
from its copy's, since it holds no counts behind that digest. `watch_checkpoint_mismatch` pages for
that checkpoint instead.

For each source, the watcher reads the contract that the input proof checks it against
(`InputProof.sourceOf`). It skips a source with no such contract, and a source whose contract counts
nothing. It then compares the checkpoint's count and hash with the contract's, as the input proof
does. A checkpoint is wrong in one of three ways:

- **mismatch:** it counts more events than the contract has emitted, or its hash differs from the
  contract's hash after that many events;
- **stale:** the contract emitted the first event that the checkpoint leaves out more than the
  allowed lag before the checkpoint's timestamp;
- **below:** it counts fewer of a source's events than the checkpoint before it that was signed
  under the same signer epoch, turn and position.

A source that the engine does not count is judged with a count and a hash of zero, as the input
proof judges it.

The watcher judges each checkpoint when its copy first holds the counts, and again once the
checkpoint's block is final. It reads what the store keeps of the checkpoint again until then. A
checkpoint that a reorganisation posts again at the same `seq` and root with other fields is judged
on the new fields.

Each poll reads up to 16 of the store's records. Up to 8 of those reads are reserved for records
that the watcher reads again, which take turns. The rest are reserved for checkpoints that the
watcher has not read yet. Reads that one kind leaves go to the other. A record is read at the next
poll when fewer than eight records of its kind are ahead of it. Each further eight records ahead of
it add at most one poll.

The watcher raises Critical `watch_inputs_false` for each fault. It raises it again at every poll
until a final block shows that the vault no longer holds the checkpoint, or that a strike has struck
the checkpoint's signer epoch. It keeps the open faults in `<data_dir>/inputs.json`, so a restart
pages them again.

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
- **Memory for the disputes.** With `[dispute]`, the watcher holds three more things beside its
  copy's replay. The first is a follower's whole engine. The second is up to two engines for the
  game it plays: a replay and a copy of it. The third is up to 2 GiB of compressed engine states,
  about 11 MB each at 100,000 accounts.
- **Measuring the replay.** This command measures it on the launch book:

  ```shell
  REPLAY_BENCH_DIR=<dir> cargo test -p engine-node --lib sequencer::recovery_scale::watch_bench -- --ignored --nocapture
  ```

- **The input counters' reads.** With `input_proof`, the watcher judges each checkpoint twice: once
  its copy holds the checkpoint's counters, and again once the checkpoint's block is final. A poll
  that judges any checkpoint reads the contract and the count of each of the six sources, which is
  12 requests to each provider. It reads up to 12 more for each checkpoint that it judges. Each
  finding that stays open adds up to three requests to each provider a poll.
- **Time to start.** Every start replays the whole copy before it follows. A watcher with an empty
  data directory first fetches the archive's completed segments. At 6,300 commands a second, a
  month of launch flow takes about ten hours to replay.
- **Keep the data directory across restarts.** A restart then fetches only what the operator has
  added since. It walks the checkpoint store's `CheckpointPosted` events from the block that its
  progress file, `<data_dir>/state.json`, names, rather than from `custody.evm.start_block`.
- **No secrets** except the alert webhooks' URLs and any API keys in the providers' URLs, which the
  config writes out. A watcher that proves also holds its submitting account's key file, which
  [Prove what it finds](#prove-what-it-finds) describes. Nothing in the data directory is a secret.

## Run one

Each release publishes a watcher image, which starts a watcher from a short config of providers,
alert routes and an account's key. The image reads the deployment's contracts, operators and
archive from the release's configurations. [Run a watcher](../../docs/watching.md) describes it.
The short config can also challenge ranges, from a second account. It can also play replay
disputes with the cloud prover, from an account that no other section uses.

Run the newest release's `engine`, since an older one cannot read the instructions of a newer
protocol version.

The steps below write the full config. A price voter needs it, and so does a watcher that sets
what the short config does not accept, such as `poll_interval`, archive mirrors or
`[prove.client]`.

1. Write the config. Start from [config/watch.toml](../../config/watch.toml), which describes every
   key. The deployment's own values go in `[custody]` (chain, vault, providers), `log_heads` and
   `[follow]`:

   ```toml
   [follow]
   operators = ["https://operator-a.example", "https://operator-b.example"]
   ```

   List every operator that may hold the keys. The watcher follows the first operator that serves
   the vault's signer, and tries the next at once when a stream fails.

   To check the input counters too, name the deployment's `InputProof` contract at the top of the
   file, beside `log_heads`:

   ```toml
   input_proof = "0x…"
   ```

   The watcher refuses to start with an `input_proof` that has no code, that serves another vault,
   or that the vault does not name as one of its dispute contracts.

   The watcher reads the id of the operators' ML-DSA-65 key from the vault, as the id that the
   vault stores for its current signer epoch. It reads the id when it starts, and again when a
   promotion moves the vault's signer to a standby's key and so starts a new epoch. `pq_key_id`
   under `[follow]` pins the id instead, as `engine verify-attestation` prints it. A watcher that
   pins it needs the new key's id after a promotion.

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

A trading server limits the requests from each client address, and the archive's bucket may limit
them too. A server over its limit answers `429 Too Many Requests`. The watcher then waits the number
of seconds that the answer's `Retry-After` gives, and sends the request again. When the answer gives
no number of seconds, the watcher waits 1 s, then 2 s, 4 s and 8 s. Each wait is at most 30 s.

A request rejected five times fails that read. At a start, the watcher then tries the next
operator, and then the archive's bucket when `follow.bucket` is set. It exits when none of them
gives the copy, and its log names the URL that each operator rejected. Start the watcher again
later, or from an address that no other client of the trading server shares.

## Prove what it finds

A watcher with a `[prove]` section in its config submits proofs to the deployment's `FaultProof`
contract. A proof is a pair of signed records that cannot both be true, from one signer epoch. A
signer epoch is the span during which one signing key is the vault's signer.

When the contract accepts a proof, it strikes the epoch's checkpoints that are not settled. A
checkpoint is settled once its challenge window has passed and no challenge holds it or an earlier
checkpoint. The contract can also retire the vault's signer and pause withdrawals and distribution
claims. It does so when the signing key is still the vault's signer. It also does so when the proof
struck a checkpoint.

### What it proves

The watcher holds these signed records:

- the checkpoints that the vault accepted, read from the transactions that posted them;
- the newest log head that `LogHeads` holds, read the same way;
- the signed heads that the operator's stream carried. These are kept in
  `<data_dir>/evidence/heads.jsonl`, with each posted head that has the form the stream carries;
- the checkpoint entries and command seals in its copy of the log;
- the version 2 answers and frames that clients hand it, some of them kept in
  `<data_dir>/evidence/answers.jsonl` and the rest held in memory, as
  [Take answers from clients](#take-answers-from-clients) describes;
- the version 2 frames that its stream carried and that a chain point signs, held in memory only.
  These are the frames at chain points, and the frame just before each bare chain point, with that
  point's ML-DSA-65 signature.

A version 2 answer or frame names the history it comes from: the signer epoch, the turn, and a log
head's `seq` and command prefix. A watcher that proves opens its stream with `version=2`, so each
frame names one. It holds one frame for each history that the frames name at a `seq`. It holds the
latest 4,096 histories that these frames and the clients' lines it holds name. Without clients'
lines, that covers more than an hour of chain points.

A trading server on an earlier release refuses a `version=2` stream. One that names no history yet,
as after a restart before its start check, closes the stream before its first frame. The watcher
then follows on version 1 for ten minutes, and asks for version 2 again after that.

Two records conflict when they share a signer epoch and a sequence number, `seq`, but name a
different state root, command prefix or seal link. The watcher compares the records it holds at
each `seq` that a page names, such as `watch_root_mismatch`. It also compares the records at the
`seq` of each signed head, answer and frame it keeps or holds. It compares them with each other at
once, and with its copy of the log once the copy has reached that `seq`.

A command seal, and a frame that no chain point signs, carries an ECDSA signature alone. Every
other record carries both an ECDSA signature and an ML-DSA-65 signature. Only a pair in which both
records carry both signatures can pay a reward, so the watcher prefers such a pair. A pair that
holds a seal, or a frame that no chain point signs, still strikes the epoch, and it can pause
withdrawals. The watcher submits such a pair when it has nothing better.

The watcher reads a posted checkpoint's or log head's signed form from the input of the transaction
that posted it. It takes that form only when both signatures verify as `FaultProof` verifies them.
The ECDSA signature must recover the epoch's signing key. The vault's ML-DSA-65 verifier must accept
the ML-DSA-65 signature. The watcher asks the verifier through a majority of its custody providers.

If a reorganisation gives the epoch another signing key, or moves the posting to another block, the
watcher reads the form again.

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

A pair that holds an artefact signed with ECDSA alone, a seal or a frame that no chain point signs,
pays nothing. The watcher sends its strike at once, with no commitment.

Before it sends a strike, the watcher simulates it. It does not send a strike that would revert. It
tries the epoch's next conflicting pair instead, and the same pair again 30 seconds later. An epoch
that an earlier proof has struck is proven again only by a pair that can claim a reward that no
proof has claimed yet.

The watcher keeps a pair whose strike would revert in `<data_dir>/proofs.json`, with both its
records. It tries the pair again after a restart. It does so even when its other stores no longer
hold the records. It keeps up to 16 such pairs for each signing key, and prefers pairs that can pay
a reward.

A strike that claims nothing, while its commitment is on chain and the reward is unclaimed, is sent
once more from a later block. If a reorganisation undoes a commitment while its strike waits, the
watcher commits again and follows the strike it already sent, which can still land. It signs no
second strike for the same pair unless the first one claimed nothing.

A strike can wait behind an unused nonce of the watcher's account, for example when another account
sent the same commitment. The watcher then fills that nonce with a zero-value transfer from its
account to itself. It signs that transfer only over a gas estimate that a majority of its custody
providers agree on. The transfer costs only gas and moves no funds.

The watcher keeps each transaction in `<data_dir>/proofs.json` before it sends it, so a restart
finds the transaction on chain or sends the same signed bytes again. Each transaction's fee cap is
twice the gas price plus the priority fee that a majority of the providers agree on.

A transaction that has not landed is sent again every 30 seconds. After five minutes, the watcher
signs it again at the same nonce, with fees an eighth higher or at the chain's current fees if those
are higher. It never signs fees that the account's balance cannot pay. It pages `watch_proof_failed`
if the transaction is a commitment or a strike.

### What a reward pays

A reward is half the self-bond, in MONKEY, of the rotation member whose turn the two records name.
The first proof of an epoch that claims the reward slashes that bond into the `FaultProof` contract.
The contract holds the other half for the member's appeal, whoever proves the fault. It burns that
half unless MONKEY stakers uphold the appeal.

The reward goes to the recipient of the earliest commitment among the proofs that name that member.
A strike whose commitment is earlier than that of the proof holding the reward takes the reward
over, if it lands before the reward can be paid out.

The contract holds the reward for one challenge window, 60 minutes in production. The watcher then
calls `FaultProof.settle`, which pays the recipient, and logs that the reward is paid. It keeps the
reward until a final block shows it paid, and settles it again if a reorganisation undoes the
payment. If the settlement fails, the watcher logs a warning and tries again 30 seconds later. The
reward stays in the contract until someone settles it, so a failed settlement does not page.

A proof pays nothing in these cases:

- the pair holds a command seal or a frame that no chain point signs, or neither record names a
  turn;
- the records name no member that held a turn while that signing key was the vault's signer;
- the member has no self-bond. The first operator is installed with none;
- the member's self-bond could not be slashed;
- another proof's commitment is earlier.

### Input proofs

With `input_proof` in its config, the watcher also proves each fault that `watch_inputs_false`
names. It proves one fault of each signer epoch at a time, since one proof strikes the whole epoch.

A strike refuses every checkpoint of its signer epoch that is still inside its challenge window. A
proof must still read its checkpoints after another proof has struck them. The watcher therefore
keeps each checkpoint with the input proof (`InputProof.keep`) as the vault accepts it, before any
fault is known. A checkpoint whose challenge window has already passed needs no keep, since no
strike refuses it.

Each poll that finds new checkpoints sends one transaction that keeps up to 64 of them, and the next
poll's transaction keeps the rest. In the
contract's tests, a keep of two checkpoints takes up to about 127,000 gas. A watcher that proves
input counters therefore pays for a keep at about every checkpoint, whether or not it finds a fault.

A checkpoint that names a turn can pay a reward. The watcher commits to the proof of such a
checkpoint only once a majority of its providers show every checkpoint that the proof reads kept.
It then sends the proof from a later block, as it does a fault proof. A checkpoint that names no
turn names no member and pays nothing. The watcher sends its proof at once, with no commitment.

The watcher takes a proof as landed once nothing is left to strike of the checkpoint. That is when
the vault no longer holds the checkpoint, or a strike has struck its signer epoch. It collects the
reward from the input proof as it does a fault proof's reward. A proof whose transaction would
revert is tried again 30 seconds later.

A proof that pays nothing took between about 164,000 and 176,000 gas in the dev scenario. In the
contract's tests, a proof that slashes a self-bond and asks the schedule to promote takes up to
about 1.1 million gas. The watcher signs each proof with a gas limit of at least 9 million. A strike
that pauses withdrawals keeps 6 million of it to promote a standby key.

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
   strike's gas limit is at least 18 million. Fund the account for at least two strikes at that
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

### Take answers from clients

A client that keeps the version 2 answers and frames it received can hand them to a watcher that
proves. The watcher then proves with them as it does with its own records.

1. Add a `[prove.client]` section to the config, naming the file that clients append to:

   ```toml
   [prove.client]
   answers = "/var/lib/engine-watch/client-answers.jsonl"
   ```

2. Have each client append one line to the file for each answer or frame. Each line is JSON with
   these fields:

   - `kind`, `answer` or `frame`;
   - `epoch`, `turn`, `position`, `seq` and `prefix`, the history it names, the prefix in hex;
   - `inner`, the hash of the rest of it, in hex. `engine verify-response` and `verify-frames`
     print it with `--answer-version 2`, and the browser verifier returns it;
   - `signature`, its ECDSA signature in hex;
   - `pq_signature`, its ML-DSA-65 signature in hex. An answer carries it in the
     `X-Engine-Signature-PQ` header, and a frame at a chain point as `pq`. For the frame just before
     a bare chain point, it is that point's `pq`. A frame that no chain point signs has none. Each
     is base64, so decode it and write it as `0x` and hex.

3. Restart the watcher. It logs `the watcher reads clients' answers`, with the file's path.

At each poll, the watcher checks up to 16 new lines that parse. It reads at most 1,024 lines and
4 MiB of the file in all. It keeps a line only when the signatures it carries verify, as
`FaultProof` verifies them, under the vault's signing key for that epoch. It warns of a line that
does not parse, is longer than 64 KiB or does not verify, and passes it over.

The watcher holds a line in memory, with the stream's frames, in two cases:

- the line names the history that its copy of the log holds at that `seq`;
- the line's `seq` is past the copy's tip.

In both cases, no record that the watcher holds at that `seq` may name another history.

At each poll, the watcher compares the lines it holds with its copy again, as the copy reaches their
`seq`. It writes a held line to `answers.jsonl` once a record that it holds, or its copy, names
another history at that `seq`. It also writes a held line that its copy has not agreed with in these
cases:

- its copy passes that `seq` without keeping its link;
- no copy is open, as after `watch_replay_refused`;
- the watcher lets the line go from memory, which holds the latest 4,096 histories that the stream's
  frames and the clients' lines name;
- the client's file is cut short.

The watcher lets a line that its copy agreed with go from memory without writing it.

The watcher writes every other line to `answers.jsonl` at once:

- a line that names another history than its copy holds at that `seq`;
- a line at a `seq` that its copy has passed without keeping its link. The copy keeps the links of
  its latest 65,536 commands;
- a line read while no copy is open;
- a line that conflicts with any record the watcher holds at its `seq`. When that record is held in
  memory, the watcher writes the record first, then the line, before it reads on.

The watcher reads on past a line that it holds in memory. A restart reads that line again and
checks it again. It holds a line that its copy agreed with again, though the copy has since passed
that `seq` without keeping its link.

Once the watcher holds 4,096 client answers, it passes over a line that is older than all of them.
A line is older when it names an earlier signer epoch, or the same epoch and a lower `seq`.

The watcher reads a line again at the next poll in these cases:

- no majority of the providers gives the same answer;
- the vault has begun the line's signer epoch at the latest block, but not yet at a finalized
  block, or the chain has no finalized block yet;
- the watcher could not yet write the line, or a record held in memory that conflicts with it, to
  `answers.jsonl`.

A line that waits holds up the lines after it, which the watcher reads again with it. A line that
names signer epoch 0, or an epoch that the vault has not begun at the latest block, does not verify.
The watcher passes it over.

The watcher keeps how far it has read the file in `<data_dir>/client.json`, so a restart reads on
from there. That place stays before the oldest line that the watcher holds in memory alone. Clients
only append to the file.

To start again from an empty file, empty it in place rather than naming a new one, while the
watcher runs. Let a poll pass before you stop the watcher. The watcher then writes each line that it
held from the file and that its copy has not agreed with. Under a new name, or in a file emptied
while the watcher is stopped, those lines are lost, and the watcher warns at its start.

### Accept answers from clients over HTTPS

A browser cannot append to a file. A watcher that proves can instead accept answers and frames on an
HTTPS route, so that a client can send the watcher the answers that the client holds.

1. Get a certificate and its private key for the watcher's host from a public CA, as PEM files.
   The watcher serves them as they are. To renew them, replace the files and restart the watcher.
   The Warning `watch_submit_certificate_expiring` fires once fewer than 14 days remain.

2. Add a `[prove.client.listen]` section under `[prove.client]`:

   ```toml
   [prove.client.listen]
   address = "0.0.0.0:8443"
   certificate = "/etc/engine-watch/route-cert.pem"
   key = "/etc/engine-watch/route-key.pem"
   allowed_origins = ["https://console.example.com"]
   ```

3. Restart the watcher. It logs `the watcher takes clients' answers over HTTPS`, with the address.

A client sends `POST /v1/evidence` with `Content-Type: application/json` and one JSON object, which
has the fields of a line of the client's file. The watcher checks the object as it checks a line of
that file. When the object verifies, the watcher appends it to the file, and the next poll reads it
with the same bounds. Anyone may submit, because each answer's signatures verify themselves.

The watcher keeps each client's address in memory, with its limits. When the table of 65,536
addresses fills, it drops the addresses whose limits have refilled. If the table is still full, it
then drops the oldest half. At the `info` level and above, the watcher logs and stores nothing about
the submitter.

The route answers with these status codes:

| Status | Meaning |
| --- | --- |
| 204 | The watcher holds the answer now, or held it already. |
| 400 | The body is not one answer or frame, or has a field the watcher does not know. |
| 403 | The request names an `Origin` that `allowed_origins` does not list. |
| 404, 405, 408 | The path is not `/v1/evidence`, the method is not `POST` or `OPTIONS`, or the body did not arrive within 10 seconds. |
| 411, 413, 415 | The request has no `Content-Length` or is chunked, its body is over `max_body_bytes`, or it is not JSON. |
| 422 | A signature has the wrong length or does not verify under its epoch's key, the epoch is 0, or the watcher holds 4,096 answers that are all newer. The watcher stores nothing. |
| 429 | The client address used its share for the minute, or all clients used the bytes. `Retry-After` says when to try again. |
| 503 | The watcher cannot check or store the answer yet. `Retry-After` says when to try again. |

A 503 has one of these causes:

- the chain cannot be read, or has no finalized block, or the watcher has not read it yet;
- the signer epoch has not begun at the watcher's last read, or at its last finalized block;
- the minute's chain calls or stored records are spent, or the queue of checks is full, which holds what
  the poll answers in 30 seconds, at most 256 submissions;
- the watcher did not answer within 30 seconds;
- the client's file is full, is locked by another process, or cannot be written.

After a 503 the answer may be in the file anyway. A write can finish while its sync fails, and the
poll may then read the record. When the client tries again, the route syncs the file and does not
append the record again. The route remembers up to 4,096 lines. It forgets all of them when it
reaches that count. It also forgets them when it restarts.

These settings of `[prove.client.listen]` bound what the route accepts. Each has a default:

| Setting | Default | Meaning |
| --- | --- | --- |
| `requests_per_minute` | 10 | Requests from one client address. An IPv6 client counts by its /64. |
| `bytes_per_minute` | 262144 | Body bytes from one client address. |
| `connections_per_minute` | 30 | Connections from one client address. The route closes a connection beyond it before its handshake. |
| `total_bytes_per_minute` | 4194304 | Bytes of the lines of records that all clients send and the route has not appended. |
| `max_body_bytes` | 65536 | The longest body, which is the longest line the watcher reads. |
| `chain_reads_per_minute` | 36 | Calls of the chain that submissions may make. It is at least 4. |
| `stored_per_minute` | 120 | Records the route may append. The watcher checks it against what a poll reads. |
| `max_file_bytes` | 1073741824 | The length at which the client's file counts as full. |

The watcher does not start when `stored_per_minute` is more than a poll reads. A poll reads 16
lines, and polls come every `poll_interval`. While `[prove.client.listen]` is set, the route should
be the file's only writer. Any other writer must hold an advisory lock on the file while it appends,
as the route does. The route waits 5 seconds for a lock that another process holds.

Each address may have three records in a minute that do not verify. A record that is still being
checked counts too. An address gets one more allowance every 20 seconds, and `Retry-After` says
when.

The route holds each address to 8 open connections and all clients to 256. A connection takes one request
and lasts at most a minute. The Warning `watch_submit_connections_full` means all 256 were open.

The watcher reads the vault's signing key for a signer epoch once, and stores it. After that it
checks an answer's ECDSA signature with no read, so a forged signature costs no read. A frame that
no chain point signs has no ML-DSA signature, so it costs no read after that.

The watcher reads the operator's attested ML-DSA key once, at its start. When a signature is made under
that key, and the vault records the key for the epoch, the watcher checks the signature itself. That
costs one call of the chain for each epoch, and no more.

For any other signature, the vault's verifier checks it, which costs up to three calls of the chain.
The watcher remembers the verdict for ten minutes, whether it accepted or rejected
the signature. A poll that reads the stored line within ten minutes does not ask again. A poll that
reads it later asks again, outside the budget of chain calls.

Some ways remain to use up what all clients share. Each makes genuine submissions wait with 503 or
429 until the limit refills, and each raises the Warning `watch_submit_saturated`:

- An attacker who holds one genuine answer can pair its ECDSA signature with forged ML-DSA
  signatures that are not made under the operator's key. An address that does so is limited to three
  records a minute.
- Anyone can send the public frames of the operator's stream. Each distinct frame costs a stored
  record.
- Many addresses can each send a few records, which uses up the bytes, the stored records or the
  queue of checks.

Records that clients submit take at most a quarter of the 4,096 places in which the watcher holds
evidence in memory. When a client sends a frame that the stream also carries, the stream's copy
replaces it, so that the frame keeps the stream's place.

To learn each client's real address, put the route behind a pass-through proxy and list the proxy:

```toml
[prove.client.listen.proxy_protocol]
trusted = ["10.0.0.0/24"]
```

A connection from a listed range must begin with a PROXY protocol version 2 header, which names the
client. The watcher believes the header only from those ranges, so list only addresses that reach
the route solely through your proxy. The Warning `watch_submit_proxy_refused` means a connection
from one of them had no valid header.

A page may submit only from an origin in `allowed_origins`, which is empty by default. Write each
origin in lower case, as a browser sends it, and leave out the port when it is the scheme's default,
443 for `https` and 80 for `http`.

The route rejects a request that carries any other `Origin` with 403. It also requires a JSON body,
so that a browser sends a CORS preflight request before it submits. A client that is not a browser
sends no `Origin`, and the list does not restrict it.

## The operator's watcher

The operator runs at least one watcher before the public opening
([Move to a new vault](vault-move.md#15-open-to-the-public)). The watcher runs on a host that is
apart from every trading server, with no key or secret of the trading servers on it.

Before the public opening, the operator also publishes the watcher's config, without the webhook
URLs, so that others can run the same one.

With no fault, a watcher has nothing to page. A watcher that is down therefore looks the same as a
watcher that is quiet. The host's monitoring must page when `engine watch` stops, or when its
`/metrics` stops answering.

## Availability challenges

Anyone who cannot get part of the log a checkpoint commits to can challenge it on the `Availability`
contract. The trading server must then publish exactly those instructions on chain before a
deadline, or the checkpoint is struck.

With `[availability]`, the watcher reads every challenge at each poll. It reads each range published
on chain back from the publication's transactions. After three failed polls it pages
`watch_published_unread` and tries at longer spaces, and it lets the range go unread once its
checkpoint is settled. A range that rehashes to the checkpoint's commitment is kept in
`<data_dir>/published/`, one file a range, named with the checkpoint it was published for.

The copy is then held to the range. An instruction that the stream or the archive serves at a
published sequence number, and that differs from the published one, is refused. One the copy already
holds raises `watch_published_mismatch`. Once the vault no longer holds the range's checkpoint, as
after a strike, the watcher drops the range and its file.

`engine replay --log <copy> --published <data_dir>/published` checks a log against the kept ranges.
A copy that took a gap from chain does not replay this way, as the replay finds a gap only where its
log lacks instructions. The watcher's own start replays such a copy through `gaps.json`.

Sometimes neither the stream nor the archive gives the instructions after the copy's last one. Once
the watcher has raised `watch_log_missing` for them, the copy takes them from a kept range that
holds them. It also takes the rest of a range whose first instructions it already holds. The replay
of the copy then goes on through them to judge every checkpoint after them.

The range holds instructions alone. The `pq` seals, MACs, signer, withdrawal and checkpoint entries
that the operator's log holds between them are missing from the copy, so they stay unauthenticated.
Each instruction is still checked by its enclave seal, and the checkpoints after the range commit to
all of them.

The watcher logs a warning that names each such gap, and keeps the gaps in `<data_dir>/gaps.json`.
Each time the watcher starts, it reads that file before it replays the copy. The operator's log may
hold a checkpoint entry at the gap's edge, which the copy lacks. A checkpoint entry restarts the
chain of seals, so the next instruction then chains from that entry. The watcher accepts this only
when the instruction's seal verifies over the entry's link, and invents no entry.

A range that the copy needs but cannot take raises Warning `watch_published_untaken`, as when
`<data_dir>/gaps.json` cannot be written. A range that does not extend the copy's chain of seals
raises Critical `watch_published_mismatch`.

With `[availability.challenger]`, the watcher also challenges a checkpoint inside its challenge
window whose instructions the copy lacks and no published range holds. It does so once
`watch_log_missing` finds those instructions missing. Either the copy has stopped short of the
checkpoint, or the copy receives the instructions too slowly to hold them in time.

The watcher waits `grace`, 5 minutes by default, from the checkpoint's posting and from the poll
that first found the copy short. The wait ends no later than 3 minutes and two poll intervals before
the challenge window closes. A copy found short late, as after a restart, is therefore still
challenged in time. The watcher challenges the first range the copy lacks, and never one its copy
holds.

The challenger account approves the current bond, $5,000 at launch and at most $40,000, from its
own key. It then opens the challenge, with that bond as the challenge's maximum. Another challenge
can be lost just before the watcher's challenge lands, which raises the bond above that maximum.
The chain then rejects the watcher's challenge and takes no USDC.

When the providers' estimate shows the rejection, the watcher sends no challenge and reads the bond
again at its next poll. When the challenge was already sent, it reverts and costs its gas. The
watcher then challenges again once three polls show that the challenge did not open.

The watcher opens one challenge at a time. It pages `watch_range_challenged` only once a majority
of the custody providers shows the challenge open.

The watcher strikes its challenge once the deadline passes unanswered. It closes its challenge once
another dispute strikes the checkpoint, and so gets its bond back.

After one of its challenges is answered, the watcher challenges nothing more until its copy moves.
It skips this stop when its copy already holds the answered range. The stop holds across a
restart.

A lost challenge's bond goes to the publisher and the checkpoint's member. A won one is credited to
the challenger in the bond escrow, and anyone pays the credit out with
`BondEscrow.claim(<challenger>)`.

```toml
[availability]
contract = "0x…"          # the deployment's Availability contract
grace = "5m"

[availability.challenger]
key_file = "/etc/engine-watch/challenger.key"   # the account's private key in hex
```

Fund the account with ether for gas and USDC for the capped bond, $40,000 at launch, since the bond
doubles after each lost challenge for 30 days. Keep the key file readable by the watcher alone. The
watcher never logs it.

The account must not be the one that `[prove]`, `[availability.responder]`, `[dispute]` or
`[quotes.challenger]` sends from, because two senders at one account take each other's nonces. The
watcher does not start on such a config. The `[availability.challenger]` account must also differ
from the staker's account that `engine vote` sends from. The voter does not start when its account
is the `[availability.challenger]` account.

### Answering challenges

With `[availability.responder]`, the watcher answers availability challenges from its copy of the
log, as a rotation-set member and a standby do. The trading server in office answers at once. The
watcher waits until a third of the deadline has passed, 40 minutes at launch, so in the usual case
it sends nothing.

The watcher publishes only a range that its copy holds. It publishes from the responder account,
and only while the range is still unpublished. It reads the challenge again before each call. It
stops once another publisher's range stands.

It raises Warning `availability_published_from_copy` when it publishes. It raises Critical
`availability_unanswered` when the range is still unpublished past half the deadline.

```toml
[availability.responder]
key_file = "/etc/engine-watch/responder.key"   # the account's private key in hex
```

Fund the account with ether for gas, about 0.05 ether. A range of 1 MiB takes about 21 million gas.
A lost challenge's bond pays only the publication that stands, so the watcher pays its own gas for a
publication that another publisher finishes first.

The account must differ from every other account that the watcher or the voter sends from. The
watcher and the voter each fail to start when it does not. The responder account must also differ
from the `availability.relayer` of every trading server and standby. Neither the watcher nor the
trading server checks that requirement.

## Price challenges

Anyone can challenge a venue price in the log on the `PriceVote` contract, with a bond of $25,000 at
launch. MONKEY stakers decide each challenge by a vote, as
[Price challenges](../../docs/security-model.md#price-challenges) describes. `engine vote` votes for
one staker. It is a process of its own beside `engine watch`, and holds no key of the trading
server's.

For each challenge, the voter reads the quote that the challenge names from the watcher's copy of
the log. It then reads the venue's published history around the quote's time. For crypto that is the
venue's trades, and for the other classes the vendor's quotes. With none, it reads the one-minute
candles or bars.

The voter answers outside when the quote lies more than its market's tolerance outside that history,
and inside when it does not. It also answers inside when the copy holds no such quote at the named
sequence number, since the challenge then names no logged price. It answers inconclusive when the
history cannot settle the quote. That is so when the window holds no history. It is also so when
every quote in the window shows the market crossed, with its bid above its ask.

A voter that cannot read the venue at all, for want of a key or because its reads fail, abstains. It
commits nothing and logs why once.

The voter keeps each decision, the reference range it was judged against and the salt of its
commitment in `<data_dir>/vote/`. `engine vote --config <file> --show <challenge>` prints one. It
commits its answer in the commit window, 12 hours at launch, and reveals it in the reveal window,
the next 12 hours.

Once the reveal window ends, the voter resolves every challenge that is still open, whether it
voted or not. It closes one whose checkpoint another dispute struck. It then settles its own
commitment and those whose slash pays its share, and claims its share. A claim leaves the voter's
USDC in the bond escrow, so the voter then pays that USDC out of the escrow to its own account.

```toml
[vote]
contract = "0x…"                       # the deployment's PriceVote contract
key_file = "/etc/engine-vote/staker.key"   # the staker's own private key in hex
node_config = "/etc/engine-vote/production.toml"   # the release's node config, for its venue symbols
min_balance = "0.05"
outbox = { dir = "/var/lib/engine-vote/alerts", max_pages = 2048, max_bytes = 16777216, max_age = "1h" }

[vote.sources.coinbase]
base_url = "https://api.coinbase.com"

[vote.sources.kraken]
base_url = "https://api.kraken.com"

[vote.sources.massive]
base_url = "https://api.massive.com"
api_key_file = "/etc/engine-vote/massive.key"

[vote.sources.alpaca]
base_url = "https://data.alpaca.markets"
key_id_file = "/etc/engine-vote/alpaca-key-id"
secret_key_file = "/etc/engine-vote/alpaca-secret-key"
```

Run it from the watcher's config:

```shell
engine vote --config watch.toml
```

The voter logs `the voter follows the price challenges`, with its account and the contract, and
then polls the vote every `poll_interval`, 30 seconds by default.

**What a voter needs.**

- **The staker's own account.** Its weight is its own stake, with its pending unstake and
  self-bond, at the block before the challenge opened. Stake it delegates still counts, and only
  this account can cast it. The account must differ from the accounts that `[prove]`,
  `[availability.challenger]`, `[availability.responder]`, `[quotes.challenger]` and `[dispute]` send
  from. The voter rejects a config that shares one.

  To compare the accounts, the voter reads those sections' key files, so the voter's user must be
  able to read them.

  Run exactly one voter for each staking key. A second voter under the same key takes the first's
  nonces. It cannot reveal a commitment that the first made, since each voter draws its own salt.

  **The key file controls the whole stake.** Anyone who reads it can vote that stake and unstake it.
  Keep the file readable by the voter's user alone, on a host that runs nothing else of value.
- **Ether for gas.** Voting takes a commit transaction and a reveal transaction. A challenge may also
  take transactions for resolving it, settling commitments and claiming a share. `vote_balance_low`
  fires below `min_balance`.
- **The current release's node config.** The voter finds each venue's product for a market in the
  node config that `node_config` names. Replace that file with the current release's whenever the
  release changes, and restart the voter. With an earlier release's file, the voter abstains from a
  quote of a product that release did not list.
- **The vendors' accounts.** Coinbase's and Kraken's histories need no key. FX, index, commodity
  and futures quotes need a Massive key on a paid plan, since only those plans serve quotes. US share
  quotes need an Alpaca key pair on a plan that serves the consolidated (SIP) feed. With the wrong
  plan, the vendor refuses the reads and the voter abstains from those votes. A quote from a source
  with no section is abstained from too.
- **The watcher.** The voter reads the copy that `engine watch` keeps in `<data_dir>/copy`, and never
  writes it. While the copy lacks the challenged instruction, the voter waits for the watcher to
  catch up. With a tenth of the commit window left, it answers inconclusive.

**What a staker risks.** A commitment reserves 10% of the voter's weight until the voter is
settled. A losing answer loses that 10%. A commitment never revealed loses 1%, so the voter must run
through the reveal window. `vote_unrevealed` fires when less than a quarter of the window is left. An
inconclusive answer is never slashed. It is paid only when the vote ends inconclusive with quorum. A
winning answer shares the losers' slashes, in MONKEY, and its side's share of the bond, in USDC.

## Quote checks

With `[quotes]` in its config, the watcher checks every venue quote in the log against its own
record of the same source. The watcher opens the venue connections that the trading server's
published config names, and reads them with the trading server's own feed code. It stores each
source's books by the venue's time.

The watcher checks each quote once the quote's window has closed. The window and the tolerance come
from the current rule set that `PriceVote` holds. At launch the window is 30 seconds either side of
the quote's time. The proposed tolerance for crypto is 15 basis points (bps). A basis point is a
hundredth of a percent.

The watcher reads the rule set at every poll. A poll that cannot read it checks and challenges
nothing, and the quotes wait for a poll that can.

The watcher compares the quote with the lowest and highest mid that its record holds for the source
in the window. When the quote lies more than the tolerance outside that range, the watcher checks
it again on the venue's published history, as `engine vote` reads it. The second check runs five
minutes after the window ends, once the venue has published that history.

The watcher reads at most one history from each venue at a time, at the request rate that the venue
allows, such as 100 requests a minute for Massive. It reads the venues at once, so a venue whose
history fails holds back no other venue's quotes. Each read runs beside the polls, so no poll waits
for one. A read ends within about 35 minutes, since each request has 30 seconds and a read makes at
most 65 requests. A read in progress does not survive a restart.

A quote outside both ranges is false. The watcher logs `the logged quote is false` for it, and
pages `watch_quote_false` for its market and source. When the config has a `[quotes.challenger]`
section, the watcher also challenges the quote on `PriceVote`.

Before the watcher pages or challenges a quote, it reads the quote again from its checked copy of
the log, as a voter does. It reads each false quote again whenever its copy is checked afresh,
with or without a challenger, and after each start. The watcher lets the quote go when the copy no
longer holds it.

The watcher also reads the market's asset class at the quote's `seq` from the same copy, as a voter
does. If the class differs from the one the quote was judged under, the watcher judges the quote
again under the new class's tolerance. Until both checks find it false again, it no longer counts
towards `watch_quote_false`. If no listing gives the market a class, the watcher lets the quote go.

A vote judges a challenge by the rule set that applies when the challenge opens. At every poll, the
watcher compares each quote's window and tolerance with those of the current rule set. When either
has moved, the watcher judges the quote again under the current rule set, on its record and on the
published history. Until both checks find the quote false again, it no longer counts towards
`watch_quote_false`. The watcher lets a quote go when the current rule set puts it inside.

A new rule set can leave a false quote's window and tolerance as they were. The quote then stays
false. Once its checked copy confirms the quote, the watcher logs `the logged quote is false` again,
with the new rule set's version as `rules`.

The second check makes a false challenge less likely, but it cannot make a challenge certain to win.

**How the watcher challenges.**

- A challenge names the checkpoint that covers the quote. That is a checkpoint the vault holds
  whose range of commands includes the quote's. The watcher's own check of checkpoints must also
  have found that checkpoint's root and command prefix to be its copy's at that `seq`. The watcher
  therefore never challenges a quote in a checkpoint over another history.
- A checkpoint whose entry the copy lacks, which raises `watch_checkpoint_unauthenticated`, still
  counts when its root and prefix match.
- The watcher stores each checkpoint that its check has agreed in `<data_dir>/judged.json`. The file
  also stores each checkpoint that the check has not agreed, whether its root differs or its
  commands have not reached the copy. Only an agreed checkpoint covers a quote. Any of them lets a
  quote go once the checkpoint is past its challenge window.
- The watcher stores a checkpoint in `judged.json` for at most a day. It drops a checkpoint sooner
  only at a poll that reads the checkpoint for a stored quote. The checkpoint must then be past its
  window, and no quote that the watcher still stores in `<data_dir>/quotes.json` may lie in its
  range of commands. Every other checkpoint stays for the full day.
- The watcher writes `judged.json` before it records that its walk of the chain has passed the
  checkpoint. A quote found false after its checkpoint left the chain's recent events can therefore
  still be challenged in it.
- Each challenge names the rule set that judged the quote. It also names the price bond that the
  watcher read and approved, as the most that the challenge pays.
- `PriceVote` rejects the challenge with `RulesChanged` when another rule set applies by the time
  the challenge lands. It rejects the challenge with `BondAboveMax` when the bond has risen above
  the maximum that the challenge specifies. A lower bond does not stop the challenge.
- Just before it sends a challenge, the watcher reads the current rule set, the covering checkpoint
  and the price bond again at the latest block. It sends nothing, and raises no alert, in three
  cases:
  - Another rule set applies. The next poll judges the quote again under that rule set.
  - The store holds another checkpoint at the covering `seq`. The next poll finds the checkpoint
    over the quote again.
  - The bond has risen above the one the watcher read. The next poll approves the higher bond, if
    the allowance falls short of it, and challenges again.
- The watcher sends at most one challenge in each poll. It writes each transaction it signs to
  `<data_dir>/nonces.json` before it broadcasts it, and sends nothing more until the chain has used
  that transaction's nonce. No two of its transactions therefore share a nonce, and no checkpoint is
  challenged while an earlier transaction waits.
- The file names its chain and vault. The watcher does not start on a file that stores transactions
  for another deployment, because they may still hold the challenger's nonces on that chain. Once
  that chain has passed their nonces, move the file aside.
- Every 30 seconds, the watcher sees to each waiting transaction. It sends a waiting challenge again
  only while it would still challenge the quote now:
  - the quote is still paged false, and the chain shows no challenge of it;
  - the challenge's checkpoint still covers the quote, and the rule set that the challenge names
    still judges it;
  - the watcher's checked copy still holds the quote, under the same asset class;
  - the latest block still holds that rule set and checkpoint, and a price bond no higher than the
    one that the challenge names.
- The watcher checks these conditions in that order. While the checked copy cannot yet say whether
  it holds the quote under the same asset class, the challenge waits. The watcher then neither sends
  it again nor reads the latest block for it.
- During that wait, the watcher still finds a changed checkpoint at the next poll. It can miss a new
  rule set, but only within the ten minutes that it waits for a sent challenge to show on chain.
- When a condition fails, the watcher sends a transfer of nothing to the challenger at the
  challenge's nonce, while the challenger's balance pays for it. Otherwise it sends nothing in the
  challenge's place, and the challenge can still land. Until the chain uses the nonce, either
  transaction can land. A challenge that lands first opens, unless `PriceVote` rejects it with
  `RulesChanged` or `BondAboveMax`.
- A reorganisation of the chain can undo a transaction after the watcher has let it go. The chain
  then waits for a nonce below the waiting transactions, which nothing would send. Once such a gap
  has stood for 30 seconds, the watcher fills each missing nonce with a transfer of nothing to the
  challenger.
- When the gas price has passed a waiting transaction's fee cap, the watcher signs it again at its
  nonce with higher fees, while the challenger's balance pays for them. The call is unchanged, so a
  challenge still names the same rule set and bond.
- While every provider rejects a waiting challenge, `watch_quote_challenge_refused` stands with
  their reasons, until the chain shows the quote challenged. The watcher logs each rejection of any
  other waiting transaction. Once a transaction has held back the challenges for ten minutes, the
  watcher pages `watch_quote_challenger_held`.
- Before it sends a challenge, the watcher also writes down how many challenges the vote holds. The
  watcher may restart, or fail to broadcast, before it records whether its challenge landed. It then
  looks for a challenge from its own account among those that the vote opened after that count.
- The watcher looks through 64 of those challenges in each poll. It sends no second challenge of
  the quote until it has looked through them all.
- A challenge whose landing cannot be read is counted as sent. The watcher waits up to ten minutes
  for it to show on chain before it challenges the same quote again.
- A challenge that reverts is not counted, and raises no alert. When the latest block holds another
  rule set, another checkpoint or a higher bond, the watcher's log line names it. The line also says
  what the next poll does, as in the three cases above. For any other revert, the next poll tries
  the challenge again.
- While one challenge of a checkpoint is open, the other false quotes in that checkpoint wait. One
  upheld challenge strikes the checkpoint, so a second challenge of it is not needed.
- When no checkpoint has covered a quote outside the watcher's record for an hour, the watcher
  writes a warning to its log. The quote cannot be challenged until a checkpoint covers it.
- Once the chain shows a challenge, the watcher reads it at every poll while it is open. If a
  reorganisation of the chain undoes the challenge, the watcher pages the quote again and
  challenges it again.
- Once the vote has ended, the watcher lets the quote go, but no sooner than an hour after it first
  saw the challenge. It does not challenge the quote again, whatever the outcome. The vote can end
  inconclusive, or the challenge can close because another dispute struck the checkpoint.
- The watcher lets a false quote go once a checkpoint that the vault holds over it is past its
  challenge window, whether or not the watcher agreed that checkpoint.
- The watcher stores the quotes that wait for their second check in `<data_dir>/quotes.json`. The
  file also records whether each quote was paged or challenged. It also records each decision to
  let a quote go while that decision waits for the copy to be checked.
- After a restart, the watcher checks each stored quote again and challenges no quote a second time.
  It pages the false quotes again, which the alert routing counts as the same episode.
- The watcher stores at most 64 such quotes for each market and source, and 10,000 in all. Past a
  limit, a new quote further outside the record takes the place of a stored one. The stored quote
  that gives up its place is the one nearest the record's range among those that may give it up. A
  quote may not give up its place once both checks find it false, or once a challenge of it is sent
  or seen on chain.
- The quote that gives up its place, or a new quote no further out, counts as unchecked, and the
  watcher pages `watch_quotes_dropped`.
- Among the quotes whose history has not been tried yet, the one furthest outside the record is read
  first.
- At its first poll after a start, the watcher resolves the quote alerts of every market and source
  that has no false quote. It also resolves again each `watch_source_unchecked` that it resolved in
  the last day. A resolution that the earlier run logged and the alert routing never received is
  then logged again. A resolution of an alert that is not open pages nothing.

**What the watcher cannot check.**

- A quote from a source that the watcher does not record raises `watch_source_unchecked`. The
  watcher names at most 64 such sources, each for a market that a listing or its record names. It
  counts the rest under one `other` market and source, in the alert and in the metric.
- A quote whose window holds no book in the watcher's record is counted as unchecked, and raises
  nothing. The quotes of a connection that was down are counted in this way, and so are the quotes
  older than the record.
- The record holds only the books that the watcher read within a window. A quiet venue's book is
  dated again at each answered ping for five seconds after it was read, and no longer. A quote in a
  window that a venue sent no update in therefore counts as unchecked. The venue published nothing
  in that window either, so a vote could not judge such a quote.
- The record stores each book at its exact time for ten minutes. When a venue sends several books
  with the same time, each of their mids counts in the range. For an older quote, the record stores
  each second's lowest and highest mid, and uses only the seconds that lie wholly inside the window.
  That range is narrower, so more of those quotes go on to the history check. Such a quote adds
  nothing to the distance metrics.
- A quote stamped more than a second after its command's time is counted as unchecked at once. The
  trading server's engine rejects such a quote.
- The record starts empty at each start, so the watcher checks only the quotes logged after it
  starts.

At each start, the watcher reads the quotes logged after the start at once. It reads the listings
logged before the start in a scan of its own, which takes about as long as reading the copy from
disk. A quote of a market whose asset class only that scan can give waits until the scan ends. The
watcher then logs `the copy's listings before the quote check's start are read, so the quotes that
waited for them are checked`.

Each section of the config has its own role:

- `[quotes.keys]` gives the watcher's own vendor keys for the live connections, each under the
  secret name that the node config's connection names. A connection that names its key by an
  environment variable takes the entry under that variable's name. The watcher never reads a key
  from its own environment. A connection whose key is not given is not opened.
- `[quotes.sources.<venue>]` gives each venue's published history, as `engine vote` reads it. The
  watcher reads the published history of Coinbase, Kraken, Massive and Alpaca only. Each of those
  venues that the watcher opens a connection to needs a section, and the watcher does not start
  without it.
- Another venue, such as Bitstamp, needs no section. A quote from such a venue that lies outside
  the record cannot be checked a second time. It counts as unchecked, and is never paged or
  challenged.
- `[quotes.challenger]` gives the challenger's key file.

**Give the watcher a vendor account of its own.** A keyed vendor allows one live connection for each
account. A key that the trading server uses would end the trading server's own connection, and
leave its markets unpriced.

```toml
[quotes]
price_vote = "0x…"                                   # the deployment's PriceVote contract
node_config = "/etc/engine-watch/production.toml"   # the release's published node config
retention = "2h"                                     # how long each source's books are stored

[quotes.keys]
massive_api_key = "/etc/engine-watch/massive.key"   # named as the node config's connection names it
alpaca_key_id = "/etc/engine-watch/alpaca-key-id"
alpaca_secret_key = "/etc/engine-watch/alpaca-secret-key"

[quotes.sources.coinbase]
base_url = "https://api.coinbase.com"

[quotes.sources.kraken]
base_url = "https://api.kraken.com"

[quotes.sources.massive]
base_url = "https://api.massive.com"
api_key_file = "/etc/engine-watch/massive.key"

[quotes.sources.alpaca]
base_url = "https://data.alpaca.markets"
key_id_file = "/etc/engine-watch/alpaca-key-id"
secret_key_file = "/etc/engine-watch/alpaca-secret-key"

[quotes.challenger]
key_file = "/etc/engine-watch/price-challenger.key"
```

At the start, the watcher logs `the watcher checks the log's venue quotes`, with the challenger's
address and each connection that it does not open.

**What each class needs.** The watcher reads each class from the same vendor as the trading server.

| Class | Live books | Published history | Cost |
| --- | --- | --- | --- |
| Crypto | Coinbase's and Kraken's public feeds | Their public trades and candles | None |
| FX, index, commodity and futures | Massive's feeds, with the watcher's own key | Massive's quotes and bars | A Massive plan that serves quotes, about $100 a month |
| US shares | Alpaca's consolidated (SIP) feed, with the watcher's own key pair | Alpaca's quotes and bars | An Alpaca plan that serves the SIP feed, about $100 a month |

The watcher shares each vendor with the trading server, so a vendor's outage blinds both of them at
once. A watcher on a second vendor for each class would not depend on that vendor, as
[the watcher calibration](../../research/watcher-calibration/README.md) describes.

**What a challenger needs.**

- **An account of its own.** The account must differ from every other account that the watcher and
  `engine vote` send from. The watcher and the voter each reject a config that shares
  one.
- **USDC for the price bond,** $25,000 at launch. The watcher approves the bond to `PriceVote`
  itself.
- **Ether for gas.** A challenge takes one transaction. When the allowance falls short of the bond,
  the watcher first sends an approval.

A challenge holds the checkpoint and every later one until the vote ends. A false challenge
therefore delays payments, and loses its bond.

When a vote returns the bond, the bond escrow holds it as a credit for the challenger. The watcher
does not pay that credit out. Pay it out as step 2 of
[`watch_quote_challenge_refused`](#watch_quote_challenge_refused) describes.

**The feed alerts are the watcher's own.** The watcher reads its connections with the trading
server's feed code, so those connections raise the trading server's feed alerts, such as
`venue_feed_down` and `venue_symbol_silent`. In the watcher's log, these alerts concern the
watcher's own connections and keys, not the trading server's. Check the watcher's keys and its
vendor plans first.

The watcher records every symbol that its connections name. Its own copy of the engine lists each
market from the newest listing in the log, on the contract that the listing makes the front at the
current time. Its connections therefore treat those symbols as the trading server's feeds do:

- A quiet symbol of the contract that the trading server prices from, or of the next contract,
  raises `venue_symbol_silent`.
- A symbol of a contract that the newest listing no longer names, such as one that has rolled off,
  raises no feed alert and is not expected to quote. Nor does a symbol of a contract more than one
  roll ahead. The watcher still records their books.
- If the watcher's copy of the engine cannot list a market's newest listing at all, the watcher
  logs a warning naming the market. It records the market's books, and expects none of its symbols
  to quote.

**Metrics.** These metrics are labelled by market:

- `engine_watch_quote_checked_total` counts the quotes checked.
- `engine_watch_quote_difference_bps` holds how far each quote lay from the book that the record
  holds at its time.
- `engine_watch_quote_largest_difference_bps` is the largest such distance since the start.
- `engine_watch_quote_challenges_total` counts the challenges sent.

`engine_watch_quote_unchecked_total` counts the quotes that could not be checked, by market and
source. It includes each quote outside the record whose published history cannot judge it, such as
a quote from a venue whose history the watcher does not read.

## Appeals

A struck member can appeal the half of its self-bond that a dispute contract holds, as
[Appeals of a held self-bond](../../docs/security-model.md#appeals-of-a-held-self-bond) describes.
MONKEY stakers decide each appeal on the `BondAppeal` contract. Neither `engine watch` nor
`engine vote` reads an appeal, so a staker who votes on appeals watches for them and votes with
`cast`.

Set `BOND_APPEAL` to the appeal contract. The vault's checkpoint store logs each dispute contract
that the vault lists, and the appeal contract is the one that answers `appealPeriod()`. Set
`VOTER` to the staked account's address, which must be the account that holds the stake:

```shell
STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
cast logs --address $STORE 'DisputeContractAdded(address indexed)' --from-block <the vault's deployment block> \
  --rpc-url $RPC
cast call <each listed contract> 'appealPeriod()(uint64)' --rpc-url $RPC
VOTER=$(cast wallet address --account <staking account>)
```

`<staking account>` is the Foundry keystore that holds the staked account's key.

1. Watch for the contract's `Appealed` events, and read each new appeal:

   ```shell
   cast logs --address $BOND_APPEAL \
     'Appealed(uint256 indexed,address indexed,uint256 indexed,address,uint8,uint256,uint64,uint64,uint64)' \
     --from-block <the block after the last one read> --rpc-url $RPC
   ```

   Each event names the appeal's id, the dispute contract and hold it appeals, the member, its
   grounds and its bond. It also names the block that its weights are read at, and the ends of its
   commit and reveal windows. Grounds `1` is a vendor's error and `2` a release's bug.

2. Judge the grounds from the strike that made the hold. The hold names the member, the signer epoch
   and the amount:

   ```shell
   cast call <dispute contract> 'holdOf(uint256)((address,uint64,bool,uint64,uint192))' <hold> --rpc-url $RPC
   ```

3. Before the commit window ends, commit an answer, `1` to uphold or `2` to reject, under a salt
   only you know. Keep the salt until you reveal. Compute the commitment on your own machine, as the
   contract's `commitmentOf` computes it, so that no provider sees the answer or the salt before you
   reveal:

   ```shell
   SALT=0x$(openssl rand -hex 32)
   CHAIN_ID=$(cast chain-id --rpc-url $RPC)
   COMMITMENT=$(cast keccak $(cast abi-encode 'f(uint256,address,uint256,address,uint8,bytes32)' \
     $CHAIN_ID $BOND_APPEAL <id> $VOTER <answer> $SALT))
   cast send $BOND_APPEAL 'commit(uint256,bytes32)' <id> $COMMITMENT --account <staking account> --rpc-url $RPC
   ```

4. After the commit window ends and before the reveal window ends, reveal the same answer and salt:

   ```shell
   cast send $BOND_APPEAL 'reveal(uint256,uint8,bytes32)' <id> <answer> $SALT --account <staking account> \
     --rpc-url $RPC
   ```

5. Once the reveal window ends, anyone can resolve the appeal. Each commitment is then settled on
   its own, which slashes a losing or silent voter and releases the rest of its reservation. A voter
   on the winning side claims its share of the slashed MONKEY, and of the bond when the appeal was
   rejected. It may claim again as more losers are settled:

   ```shell
   cast send $BOND_APPEAL 'resolve(uint256)' <id> --account <staking account> --rpc-url $RPC
   cast send $BOND_APPEAL 'settle(uint256,address)' <id> <voter> --account <staking account> --rpc-url $RPC
   cast send $BOND_APPEAL 'claim(uint256)' <id> --account <staking account> --rpc-url $RPC
   ```

   `<voter>` is the address of the voter whose commitment you settle. Use your own `$VOTER`, or the
   address of another voter in the appeal. The contract's `Committed` events list the appeal's
   voters:

   ```shell
   cast logs --address $BOND_APPEAL 'Committed(uint256 indexed,address indexed,uint256,uint256)' <id> \
     --from-block <the appeal's block> --rpc-url $RPC
   ```

   - `<the appeal's block>` is the block of the appeal's `Appealed` event from step 1.
   - In the output of `cast logs`, the voter is the third topic, after the event's signature and the
     appeal's id.

   Settle each losing voter before you claim, so that its slash is in the pool you share.

6. After an appeal ends without quorum, check that its bond reached the house. The resolution tries
   to pay it, and a payment that fails leaves the bond owed. Pay what is owed, and check that
   nothing is left:

   ```shell
   cast call $BOND_APPEAL 'houseOwed()(uint256)' --rpc-url $RPC
   cast send $BOND_APPEAL 'payHouse()' --account <staking account> --rpc-url $RPC
   cast call $BOND_APPEAL 'houseOwed()(uint256)' --rpc-url $RPC
   ```

   The last command prints `0`.

**What a staker risks.** A vote on an appeal puts stake at risk as a price vote does. A commitment
reserves 10% of the voter's weight until the voter is settled. A losing answer loses that 10%, and a
commitment never revealed loses 1%. A staker's weight is its stake at the block that the event
names.

A hold that no one appeals within the appeal period is burned at anyone's call:

```shell
cast send $BOND_APPEAL 'burnUnappealed(address,uint256)' <dispute contract> <hold> --account <staking account> \
  --rpc-url $RPC
```

## Replay disputes

The replay dispute game settles a challenge of a checkpoint whose state root the published
instructions do not produce. The challenger and each defender narrow the instructions down to one
step of one instruction, and a zero-knowledge proof of that step decides. The game takes a
challenge only once the vault names it among its dispute contracts, as
[Name the replay dispute game](deploy-and-rollback.md#name-the-replay-dispute-game) describes.

With `[dispute]`, the watcher reads the game's challenges at each poll, up to 64 new ones a poll.
Once it has read them all, it challenges each checkpoint that `watch_root_mismatch` names and that
its account has not challenged before. That holds across restarts, because the watcher reads its
account's earlier challenges back from the game first. A checkpoint posted again at the same
sequence number under a later signing key is another checkpoint, and the watcher challenges it too.

The watcher reads the latest block that the custody providers agree on, and the chain can still
replace that block. The watcher therefore reads each challenge again at every poll until the chain's
final block holds it, or until its first move's time has passed. A challenge or defence that the
watcher sent counts as made until a read of a later block shows that the chain dropped it. The
watcher then sends it again, and logs that a reorganisation took it.

The watcher plays its disputes separately from following and judging. It therefore goes on following
and judging while a dispute replays the log or waits for its transaction to land. Its first dispute
poll after a start replays the copy from its first instruction, and stores the engine's state at
each checkpoint. Later polls replay only what the copy gained, and each move replays from the newest
state stored.

A start first replays the whole copy before it follows, and the first dispute poll then replays it
again. The start's replay runs at about 6,300 commands a second, so a month of launch flow takes
about ten hours. The dispute poll's replay runs on one thread. A round's replay on the launch book
ran at about 2,700 commands a second, which puts the same month at about a day.

Until both replays end, the watcher sends no challenge, defence or move. A watcher restarted while
it holds games misses every move due in that time, and loses those games.

- **The challenge.** It names the state root and the command prefix that the watcher's copy reaches
  at the checkpoint's `seq`. The game refuses a challenge outside the checkpoint's challenge window,
  60 minutes at launch. A challenge that the chain refuses, or whose send fails, pages
  `watch_replay_challenge_failed`. The alert resolves when a challenge lands, when the copy reaches
  the root after all, or when the window passes.
- **A false parent.** The game takes the checkpoint's parent as agreed by both sides. The watcher
  therefore challenges only once its copy reaches the parent's root and prefix, and otherwise logs
  that the challenge waits for the parent's. The parent's challenge holds every later checkpoint,
  and a strike of the parent strikes them too.
- **The page.** Once the challenge lands, the watcher pages `watch_replay_challenged`, also for a
  challenge that lands after its send was taken as failed. The challenge holds the checkpoint, and
  every later one, until it resolves.
- **The moves.** The watcher plays each game of its challenges from its copy, one move a poll. It
  logs `replay dispute move sent` for each move, with the `challenge`, the `game` and what it sent.
- **A failed move** is logged as `replay dispute move failed`, with the reason, and tried again at
  the next poll. Each move has 30 minutes at launch from the move before it, and a defence's first
  move 30 minutes from the challenge. A side that misses its move loses its game.
  It pages `watch_replay_move_failed` when a move fails: the chain refuses it twice in a row, it
  cannot be computed for a quarter of a move's time, or its time passes.
- **A lost game** pages `watch_replay_game_lost` once, even when its challenge has ended too. A
  start also pages it for a game that ended while the watcher was down, within a week of its
  challenge.
- **The end.** The watcher settles each challenge once its games have ended. If it wins every game,
  the checkpoint's signer epoch is struck, and the member that the checkpoint names loses its
  self-bond. Half of the bond is held for the member's appeal, and the watcher's account is paid the
  rest.

With `defend = true`, the watcher also defends each challenge of a checkpoint whose root and
command prefix its copy reaches, from a parent whose root and prefix its copy reaches too. It takes
one of the three open slots, and logs `defending a checkpoint the replay reaches`. It then plays
that game from its copy too.

The watcher defends only while at least half of the first move's time is left, 15 minutes at
launch, so that it has time to compute its first move. When the challenger asks for the instruction
that the defence opened with, the watcher publishes it from its copy. A publication that matches is
paid its gas from the challenger's deposit.

Before its first bond, the watcher approves the game to take the account's USDC for every bond.
Each challenge and each open defence posts the replay bond that the bond escrow currently sets. The
bond is 25,000 USDC at launch, and at most 200,000 USDC.

Each challenge, open defence and request for an instruction's publication specifies the bond or
deposit that the watcher has just read as the most it pays. When a lost challenge raises the bond
before the call lands, the game rejects the call and takes no USDC. The watcher reads the bond again
and sends the call again at a later poll.

The game ends with a proof of its last step, which anyone may make within the proof window, 6 hours
at launch. With no proof, the game ends inconclusive and the checkpoint stands. The challenger then
forfeits a fifth of its bond, and so does an open defence of that game. A watcher that proves its
own games therefore does not depend on anyone else to make the proof.

With `[dispute.prover]`, the watcher proves the last step of each game it plays. It proves on its
own machine, with the releases' guest programs and the `engine-guest` tool that runs them.
[The guest's README](../../guest/README.md) says how to build both.

Once the proof is made, the watcher opens a verification session. It then sends the verifier one of
the proof's transactions at each poll. Each proof measured on the SEV-SNP test host took 69
transactions, of at most about 22 million gas each. Once the session verifies, the watcher decides
the game.

```toml
[dispute]
contract = "0x…"                               # the deployment's ReplayDispute game
key_file = "/etc/engine-watch/dispute.key"     # the account's private key in hex
defend = false                                 # true also defends checkpoints that the copy reaches

[dispute.prover]
backend = "local"                              # proves on this machine
engine_guest = "/opt/engine-guest/engine-guest" # the host tool, from scripts/build-guest-host.sh
guests = ["/opt/engine-guest/guest.elf"]        # each release's guest program, from scripts/build-guest.sh
work_dir = "/var/lib/engine-watch/prover"      # the prover's own directory
at_once = 1                                    # proofs that run at once; 1 when left out
```

- **The guests.** A checkpoint is judged by the guest program of the release that was current when
  the checkpoint was posted. Build each guest from its release's commit. The watcher proves a game
  with the guest whose program hash the release records. When no guest matches, it pages
  `watch_replay_move_failed` and proves nothing.
- **A new release.** When the vault moves to a new release, add the new release's guest to `guests`
  and restart the watcher. Keep the earlier guest while any game over that release's checkpoints
  can still play.
- **The machine.** SP1's prover reads its worker settings from the watcher's environment, in
  variables that start with `SP1_WORKER_`. On the SEV-SNP test host, which has 24 cores, each of
  them was 1, as in `scripts/dev-guest.sh`. There, a proof of one step of an order took about 4
  minutes and peaked at 23 GiB of memory. A step at the guest's budget of 250 million cycles takes up
  to the whole 6-hour window there.
- **The work directory.** Each proof keeps its input, its proof, its parts and the tool's logs in a
  directory of its own there, named by the statement's hash. After a restart, the watcher reads back
  a proof that it has already made. Remove a proof's directory once its game has ended.
- **Several games.** Games that reach their proof together wait for the prover, and the game whose
  proof window closes first is proved first. Proofs of small steps take minutes each, so many fit
  in one window. A proof at the guest's budget fills the window by itself. Raise `at_once` only when
  the machine has memory and cores for each proof at once.
- **Failures.** A proof that fails is made again a minute later. A failure that lasts for a quarter
  of a move's time pages `watch_replay_move_failed`. The watcher also pages it when the proof cannot
  finish in time, in two cases:
  - the proof still waits for the prover, and less than a quarter of the proof window is left;
  - the window closes with no session of the proof open.

  A transaction that the verifier rejects pages it too, once it has failed for a quarter of a
  move's time.

Fund the account with ether for gas, and with 240,000 USDC for each game that it may play at once.
That covers the replay bond, at most 200,000 USDC, and the availability bond that a request for the
game's instruction deposits, at most 40,000 USDC.

Keep the key file readable by the watcher alone. The watcher never logs it. Two senders at one
account take each other's nonces, so use an account of its own:

- The account must differ from the `[prove]`, `[availability.challenger]`,
  `[availability.responder]` and `[quotes.challenger]` accounts. The watcher does not start when two
  of its sections specify key files for the same account.
- The account must also differ from the staker's account that `engine vote` sends from. The voter
  refuses to start when its account is one that the watcher sends from.

The bond escrow and the game each credit what they pay the account. The watcher does not pay its
credits out. Anyone pays a credit out with `claim(<account>)` on the contract that holds it.

### Proving on a cloud instance

A watcher need not keep proving hardware running for a dispute that may never come. With
`backend = "cloud"`, the watcher starts a Compute Engine instance from the release's prover image
for each proof. The instance boots Container-Optimized OS and runs the prover image with Docker. It
writes the proof's parts to a Cloud Storage bucket and reports a status there. The watcher deletes
the instance once it reads the status, and then downloads the parts.

```toml
[dispute.prover]
backend = "cloud"
project = "my-prover-project"                  # the Compute Engine project
bucket = "my-prover-bucket"                    # carries each input in and each proof's parts out
credentials = { file = "/etc/engine-watch/prover-key.json" } # the service account key below
instance_service_account = "prover-instance@my-prover-project.iam.gserviceaccount.com"
work_dir = "/var/lib/engine-watch/prover"      # each proof's parts, once read back
name_prefix = "watcher-a"                      # this watcher's own prefix in the project
at_once = 2                                    # instances that run at once; 1 when left out
boot_timeout = "10m"                           # from the request to the prover's start; 10m when left out
max_run = "7h"                                 # the cloud deletes an instance after this; 7h when left out

[[dispute.prover.images]]
program = "0x…"                                # the program hash the release record stores
image = "us-docker.pkg.dev/my-prover-project/prover/engine-prover@sha256:…"

[[dispute.prover.placements]]                  # tried in this order
zone = "us-central1-a"
machine_type = "g2-standard-48"                # a GPU machine type, proposed
gpu = true
hourly_usd = 4.0                               # proposed

[[dispute.prover.placements]]
zone = "us-east4-a"                            # the same type in a second region
machine_type = "g2-standard-48"
gpu = true
hourly_usd = 4.0

[[dispute.prover.placements]]
zone = "us-central1-a"
machine_type = "c3-standard-88"                # the CPU fallback, proposed
hourly_usd = 4.6                               # proposed
```

- **The images.** Each release's prover image holds that release's guest. Copy the image that the
  release publishes into a registry that the instances can pull from, such as Artifact Registry in
  the project, by its digest. [Run a replay dispute's prover](../../docs/proving.md) says how to
  check an image. List the program hash that each release records beside its image.
- **The placements.** A placement is a zone and a machine type that an instance may start in. The
  watcher tries the placements in turn, and the first instance whose prover starts within
  `boot_timeout` runs the proof. When a proof fails on a placement, the watcher tries the other
  placements first for that proof.
- **The boot timeout.** `boot_timeout` is 10 minutes by default. It counts from the watcher's
  request for the instance. It covers the instance's creation and boot, the GPU driver's
  installation and the prover image's download.
- **A placement that fails.** When the cloud rejects a placement, as when a zone has no capacity
  left, the watcher pages Warning `prover_fallback` and tries the next. When every placement fails,
  it pages Critical `prover_unplaced`, and tries them all again a minute later.
- **The proposed values.** The machine types and prices above are proposed. The measurements of the
  guest's proofs on cloud GPUs and CPUs set them.
- **The boot disk.** Each instance's boot disk is `disk_gb` in size, 100 GiB by default, of type
  `disk_type`, `pd-balanced` by default. The G2 and C3 machine types reject a `pd-standard` disk.
- **The key's account.** Give it a role of its own that can only create, read, list and delete
  instances in the project, and act as the instance's account. Give it the bucket's Storage Object
  User role, and nothing outside the project. The permissions it needs are listed below.
- **The instance's account.** Give it the bucket's Storage Object User role and the image
  registry's Artifact Registry Reader role.
- **The network.** Each instance joins the project's `default` network with an external address,
  through which it reaches the bucket and the registry. It takes no inbound connection, so the
  network needs no firewall rule that admits one. A project whose organisation removes the
  `default` network or forbids external addresses rejects every instance.
- **The bucket.** Each proof's objects are under the watcher's prefix and the statement's hash. The
  input is there, and each instance writes its parts, log and status under a prefix of its own,
  named by the instance. The `done` object holds the name of the instance whose parts are all
  uploaded. The watcher never deletes these objects, so add a lifecycle rule that deletes objects
  older than 30 days.
- **The prefix.** Each instance's name starts with `name_prefix`, and its `engine-prover` label
  holds it. Each side that shares a project needs a prefix of its own. A prefix starts with a
  lowercase letter and holds lowercase letters, digits and hyphens, up to 40 characters in all.
- **The instances' lives.** The watcher deletes an instance once its proof ends, fails or runs past
  its time. Every five minutes, and once when it starts, the watcher deletes each instance with its
  prefix that no proof of its own run owns. That covers an instance that a stopped watcher left,
  and one whose deletion failed. A failed deletion pages Warning `prover_cleanup_failed` until a
  later pass deletes the instance.
- **The longest run.** The cloud deletes any running instance once it has run for `max_run`, with
  its disk, even when no watcher runs. An instance keeps running after its proof ends, until the
  watcher or the cloud deletes it, so that this limit applies to it. Set `max_run` longer than the
  longest proof window plus `boot_timeout`.
- **A stopped instance.** Each instance stops for its host's maintenance, as a GPU instance must.
  The cloud's limit does not apply to a stopped instance. Only a watcher's sweep deletes it, so its
  disk costs money until a watcher with its prefix runs. When you retire a watcher, delete every
  instance whose `engine-prover` label holds its prefix.
- **A restart.** A watcher that restarts while an instance proves deletes that instance, and proves
  the step again. A proof that an instance finished before the restart is read back from the
  bucket, with no new instance. A read of the bucket that fails then is tried again a minute later,
  rather than proving the step again.
- **Several games.** Proofs due at once each get an instance, up to `at_once`. Past the limit, they
  wait, and the proof whose window closes first starts first.
- **Cost.** When an instance ends, however it ends, its log line gives its machine type, zone, name,
  start-up time, proving time and cost, from the placement's `hourly_usd`. The sweep logs each
  instance that it deletes. The metric `engine_prover_instances` counts the instances that the
  watcher has asked for and not yet seen deleted.
- **The key.** A key file that is missing or cannot be used pages Warning `prover_key_unusable` when
  the watcher starts. The watcher then proves nothing until it restarts with a usable key.

The key's account needs these permissions:

- `compute.instances.create`, `compute.instances.get`, `compute.instances.list` and
  `compute.instances.delete`;
- `compute.instances.setMetadata`, `compute.instances.setLabels`,
  `compute.instances.setScheduling` and `compute.instances.setServiceAccount`;
- `compute.disks.create`, `compute.subnetworks.use`, `compute.subnetworks.useExternalIp` and
  `compute.zoneOperations.get`;
- `iam.serviceAccounts.actAs`, on the instance's account alone.

## Alerts

[Alerts](alerts.md#log-watcher) lists each alert with its level. The log of the watcher carries the
fields named below.

With `[availability.responder]`, the watcher also raises the availability alerts that a trading
server raises: `availability_challenged`, `availability_published_from_copy` and Critical
`availability_unanswered`. The first and the last name `answers_as = "copy"`. The second names
the challenge, the checkpoint's sequence number and the responder account as `relayer`.

Follow [Availability challenges](feed-and-custody-failures.md#availability-challenges). For the
watcher, a failed publication most often means that the responder account is out of ether.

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

   A checkpoint may conflict with another signed artefact of its epoch. A watcher configured to
   prove then submits the two to the fault proof itself, and pages `watch_proof_submitted`. Anyone
   else can submit the same records. The strike retires the signing key without the guardian.
   [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes what follows.

   A watcher with `[dispute]` also challenges the checkpoint on the replay dispute game, and pages
   `watch_replay_challenged`.

**Changes the live system.** Only the guardian's calls do, and the owner approves them.

A watcher may start after the operator has stopped, with nothing kept. It then reads the archive's
bucket alone (`follow.bucket`). It reads the log's ranges, and the tail of the newest checkpoint
that the vault accepted and that the bucket holds.

A checkpoint that a thief posts extends the vault's latest checkpoint. The commands that it covers
are therefore past every tail that the operator's own checkpoints name. A watcher that started after
the operator stopped, with nothing kept, raises `watch_log_missing` for the thief's checkpoint, not
`watch_root_mismatch`. That page is the one that an availability challenge acts on. It marks a
checkpoint over commands that nobody serves.

### `watch_replay_challenged`

Critical. The watcher challenged a checkpoint on the replay dispute game, because its replay does
not reach the checkpoint's root. The fields name the `seq` and the `posted_root`.
`watch_root_mismatch` has fired for the same checkpoint.

1. Follow the steps of [`watch_root_mismatch`](#watch_root_mismatch). The challenge holds payments
   against the checkpoint, but it does not replace the guardian's response to a false checkpoint.
2. Find the challenge's id in the `challenge` field of the watcher's `replay dispute move sent`
   lines, and read the challenge:

   ```shell
   cast call $REPLAY_DISPUTE 'challengeOf(uint256)((address,uint64,uint8,uint8,uint8,bool,uint64,uint64,uint64,uint64,uint16,uint64,bytes32,bytes32,bytes32,uint256,(bytes32,bytes32),(bytes32,bytes32)))' <challenge> --rpc-url $RPC
   ```

   `$REPLAY_DISPUTE` is the game, the `[dispute]` contract. The answer's first field is the
   challenger, the watcher's account. Its third field is the status: `1` while open, `2` once the
   checkpoint is struck, `3` lost, `4` inconclusive and `5` closed.
3. While the challenge is open, check that the watcher logs a move within each move's time, 30
   minutes at launch. `replay dispute move failed`, `replay dispute poll failed` and the page
   `watch_replay_move_failed` name what failed. Check the account's ether and USDC:

   ```shell
   cast balance <account> --ether --rpc-url $RPC
   cast call $USDC 'balanceOf(address)(uint256)' <account> --rpc-url $RPC
   ```

   `<account>` is the challenger's address from step 2. **A game whose move is missed is lost,** so
   fund the account at once if either balance is short.

   **Changes the live system.** Funding the account is a transfer, and the owner must approve it.

**How to tell it is resolved.** The challenge's status is no longer `1`. A status of `2` means the
checkpoint is struck, as [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck)
describes.

**When to escalate.** Tell the owner at once. A false checkpoint is an incident whatever the
challenge's outcome.

### `watch_replay_move_failed`

Critical. A move of the watcher's in a replay dispute game failed, in one of four ways:

- the chain refused it at two reads in a row;
- the watcher could not compute it for a quarter of a move's time, 7.5 minutes at launch;
- its time passed before the watcher made it;
- the watcher's proof of the game's last step cannot finish in time.

The `challenge` and `game` fields name the game, and the message names the move and the reason. A
side that misses its move loses its game and its bond. The same steps find why a game paged
`watch_replay_game_lost`.

1. Read the game's state, and the account's ether and USDC, as step 3 of
   [`watch_replay_challenged`](#watch_replay_challenged) describes.
2. A refusal that names the move's time means the watcher fell behind. Check the poll's
   `replay dispute poll failed` lines and the custody providers. A refusal that names a claim means
   that the watcher's copy disagrees with what the game holds. Replay the log again, as step 1 of
   [`watch_root_mismatch`](#watch_root_mismatch) describes.
3. A move that could not be computed names the reason in its `replay dispute move failed` lines.
   The watcher computes no move from a copy that does not stand at the claim the game agrees at the
   round's start. Rebuild the copy from the archive, as step 1 of
   [`watch_root_mismatch`](#watch_root_mismatch) describes. A failed read of the other side's
   claims or list needs an endpoint that serves the game's logs, so check the custody providers.
4. A proof that cannot finish names the reason and the proof's statement hash. When the release
   records a guest program that no guest has, build that release's guest from its commit, as
   [the guest's README](../../guest/README.md) says, and add it to `[dispute.prover] guests`.
5. For any other reason, read the tool's logs, `prove.log` and `parts.log`, in the directory under
   `work_dir` that the statement hash names. A proof that runs out of memory needs a machine with
   more. Anyone may prove the step within the proof window.
6. Restart the watcher once the cause is fixed. It reads its games back from the game, and plays
   on from where each stands.

**How to tell it is resolved.** The watcher logs `replay dispute move sent` for the game, or the
challenge is no longer open. A lost game's page does not resolve.

**When to escalate.** Tell the owner at once. A lost game forfeits the account's bond.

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

### `watch_checkpoint_unauthenticated`

Warning. The copy took the instructions of a range from chain, because the operator published them
there and served them nowhere else. That gap in the copy lacks the checkpoint entry at a posted
checkpoint's `seq`. The next instruction's seal proved that a checkpoint stood there, at the root
that the copy's replay reached.

The watcher compares the root, the prefix, the inputs digest and the timestamp, and they match. With
`input_proof` in its config, it also judges the checkpoint's input counters. No entry stands for the checkpoint's seal link, points
root, epoch and assignment, so those are unchecked. The alert names the `seq` and the gap's first
and last sequence numbers.

The copy has passed the `seq`, so it cannot take the entry any more. The watcher reads the vault's
record of each warned checkpoint again in turn, within each poll's reads. The alert resolves once a
read shows that the vault no longer holds the checkpoint.

1. Find the file of the segment that the operator's manifest lists for the `seq`:

   ```shell
   FILE=$(curl -sSf $OPERATOR/v1/archive/manifest.jsonl | jq -r --argjson seq $SEQ 'select(.first_seq <= $seq and .last_seq >= $seq) | .file')
   echo $FILE
   ```

   It prints one file name. A read that fails prints curl's error. No output from a read that
   succeeds means that the manifest lists no segment holding the `seq`.

2. Fetch the checkpoint entry at the `seq` from that segment:

   ```shell
   curl -sSfL $OPERATOR/v1/archive/$FILE | zstd -dcf | jq -c --argjson seq $SEQ 'select(.entry == "checkpoint" and .seq == $seq) | .v3'
   ```

   It prints the entry's `v3` fields as one JSON line. A segment that has left the server's host
   redirects to the bucket's compressed range for the segment's first sequence number, and `zstd -dcf`
   decompresses it. A segment can start in an earlier range than the one that holds the `seq`, so that
   range may not hold the entry. It passes a segment the server serves itself through unchanged.
   A failed read prints curl's error. If this prints nothing, go on to step 3 first.

3. Read the bucket's range object that holds the `seq`:

   ```shell
   export ARCHIVE=https://<archive.public_url's host>/log/<custody.chain_id>/<custody.vault, lower case>
   RANGE=$(printf '%020d' $(( SEQ / 10000 * 10000 )))
   curl -sSf $ARCHIVE/$RANGE.jsonl.zst | zstd -dc | jq -c --argjson seq $SEQ 'select(.entry == "checkpoint" and .seq == $seq) | .v3'
   ```

   It prints the entry's `v3` fields as one JSON line. A read that fails prints curl's error. When
   both this step's read and step 2's read succeed and print nothing, the operator does not serve
   the entry. A read that failed is no evidence, so repeat it, after checking `$OPERATOR`,
   `$ARCHIVE` and the link to the server.

4. Read the store's record for the `seq`, as step 2 of `watch_checkpoint_mismatch` does. Compare
   its seal link, points root, epoch and assignment with the entry's `v3` fields. Treat a difference
   as `watch_root_mismatch` does.
5. If both reads in steps 2 and 3 succeeded and neither printed the entry, the operator withheld
   it. Tell the owner, with the alert's message. If a read failed, fix it and repeat it first.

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

Warning. A posted checkpoint or head names commands that the copy does not get in time. The alert
fires in two cases:

- The copy's last command has not moved for `log_grace`. Either the copy already holds every command
  that the operator has said that it has, or no operator or bucket serves any more commands.
- The copy is still receiving a checkpoint's commands, but too slowly to hold them in time for a
  challenge. The message then says that the copy receives the commands too slowly.

The message names the missing range, and `kind` says whether a checkpoint or a head names it. Either
the operator does not serve the commands, or serves them too slowly, or the watcher receives them
too slowly.

1. Find the alert's lines in the watcher's log. The watcher logs one at every poll while the alert
   is open. For a copy that has stopped, each line reads
   `the copy cannot get commands <from> to <to>`. For a slow copy, each line reads
   `the copy is receiving commands <from> to <to>`. The number `<from>` is the copy's next command.
   Set `FROM` to it.
2. Ask the operator's archive for the range:

   ```shell
   curl -sSf $OPERATOR/v1/archive/manifest.jsonl \
     | jq -c --argjson from $FROM 'select(.last_seq >= $from)'
   ```

   The command prints one line for each listed segment that ends at or after `$FROM`. A read that
   fails prints curl's error. The archive lists completed segments only. No output from a read that
   succeeds therefore means that no completed segment holds the range yet.
3. If the copy has stopped, check whether the operator serves the range. If the operator serves it,
   the watcher is failing to follow the operator's stream. Look for `watch_follow_failed`.
4. If the copy is slow, tell the owner, with the alert's lines from step 1. The operator's stream,
   the watcher's network and the watcher's host can each make the copy slow. A watcher whose replay
   falls behind, as after a restart, receives commands slowly however fast the operator serves
   them. **A challenge from a slow watcher costs the operator the gas to publish the range, and
   costs the challenger its bond.**
5. If the operator does not serve the range, tell the owner. A checkpoint over commands that nobody
   can read cannot be replayed. With `[availability.challenger]`, the watcher challenges the range.
   The operator must then publish it on chain, or the checkpoint is struck.

The copy must hold a checkpoint's commands before a set time, which comes before the checkpoint's
challenge window closes. The time left after it allows for the availability `grace`, for two poll
intervals and for 3 more minutes in which a challenge can land.

At launch, the challenge window is 60 minutes, `grace` is 5 minutes and the poll interval is 5
seconds. The copy must then hold the commands within 51 minutes and 50 seconds of the checkpoint's
posting.

Once the copy has waited `log_grace` for a checkpoint, the watcher measures the copy's pace. The
pace is the number of commands that the copy has received since the wait began, divided by the time
since then. A copy whose pace would not reach the checkpoint before the set time is missing the
commands. After the set time, a copy that has not reached the checkpoint is missing them at once.

A challenge window no longer than that allowance leaves no set time. The watcher then logs a warning
when it first reads the window. It raises the alert only for a copy whose last command has stopped
moving. A checkpoint whose challenge window has closed has no set time either, unless the watcher
has already raised the alert for it.

### `watch_published_mismatch`

Critical. A range published on chain matches the checkpoint's commitment, and the copy holds another
history over it. The alert fires in two cases:

- The copy holds an instruction at a sequence number other than the one the range holds there.
- The range's instructions after the copy's last one do not extend the copy's chain of seals.

Either way, the operator's log or the archive served another history. The `seq` and `challenge`
fields name the instruction, or the first one the copy did not take, and the challenge whose range
it is.

1. Keep the copy and `<data_dir>/published/` as they are, as [Keep the
   evidence](incident-response.md#keep-the-evidence) describes.
2. Tell the owner at once. A log whose instructions differ from those the checkpoint commits to is a
   false history.

### `watch_published_unparsable`

Critical. A range published on chain matches the checkpoint's commitment, but one of its entries is
not an instruction. The checkpoint therefore commits to a log that cannot replay. The `challenge`
and `seq` fields name the challenge and the entry. The watcher does not read the range again.

1. Keep `<data_dir>/published/` and the challenge's id. The entry's bytes stay on chain in the
   challenge's publish calls.
2. Tell the owner at once. A checkpoint over a log that cannot replay is a false checkpoint.

### `watch_published_unread`

Warning. A range published on chain has not been read back for three polls, so the copy is not yet
held to it. The `challenge` field names the challenge. The watcher tries again at longer spaces. The
alert resolves once it reads the range back, or once the range's checkpoint is settled, when it lets
the range go unread.

1. Check the custody providers' logs for refused `eth_getLogs` reads, and check
   `custody_rpc_provider_failed`.
2. If every provider refuses, add one that serves logs back to the challenge's opening.
3. If the providers answer, the range may have been published through another contract, such as a
   wallet contract. The watcher cannot read such a publication back. Tell the owner, who can read it
   from the transactions' traces.
4. Find each provider that did not read the calls, by its configured name. When no provider read
   them, the `watch_published_unread` alert names each provider and the reason. When at least one
   provider read them, the watcher logs a warning that names each provider that did not:
   `some providers did not read the publish calls`. The reasons are these:
   - `the calls read pass what one read gathers`: the publication takes more than the 64 MiB the
     watcher reads from each provider.
   - `the scan passed 60s`: the provider took longer than the minute the watcher gives it.

   Tell the owner, who can read the range from the transactions.

### `watch_range_challenged`

Warning. The watcher challenged a range of a checkpoint whose instructions neither the operator nor
the archive served within the grace. The `seq` and `index` fields name the checkpoint and the range.
Payments against the checkpoint and later ones wait until the trading server publishes the range, or
until the challenge is struck once its deadline passes, which the watcher does itself.

1. Check the challenge on the contract, as [Availability
   challenges](feed-and-custody-failures.md#availability-challenges) describes.
2. Check why the copy lacks the range: look for `watch_follow_failed` and `watch_log_missing`.

### `watch_challenge_refused`

Warning. The chain refuses the watcher's challenge of a range that no open or published challenge
holds. The `seq` and `index` fields name the checkpoint and the range, and `bond` and `balance` give
the bond that the watcher read and the challenger's USDC, in base units.

The alert also fires when the bond rose after the watcher read it, as when another challenge was
lost just before. The watcher then reads the new bond at its next poll. Nothing needs doing once
`watch_range_challenged` follows. If the challenger cannot pay the new bond, the alert fires again
with the new bond in `bond`. Follow the steps below in that case.

1. Pay out any credit that the bond escrow holds for the challenger with
   `BondEscrow.claim(<challenger>)`. Then fund the account with USDC for the capped bond, and with
   ether for gas.
2. If it is funded, check that the checkpoint is still inside its challenge window. The watcher
   tries again at each poll.

### `watch_replay_refused`

Critical. The replay refused an entry that the operator sealed, so the log does not replay to its
own state. The watcher stops following and judges no checkpoint posted after that. It plays on the
replay dispute games it holds from the copy it has. It still challenges each checkpoint it found
false before it stopped, and defends a checkpoint that the copy reaches.

The message gives the replay's reason. `engine replay --log $OPERATOR` shows the same refusal
outside the watcher. A log that does not replay is the same fault as a false checkpoint. Follow
`watch_root_mismatch`'s steps 2 and 3. The watcher keeps paging until it is restarted.

The same alert fires when the copy could not keep the instructions of a range from chain that its
replay had taken, as on a full disk. The message then says that the copy did not keep them. Free
the disk and restart the watcher, which opens the copy again from what it holds.

### `watch_published_untaken`

Warning. A range published on chain holds the instructions after the copy's last one, and the copy
did not take them. One cause is that `<data_dir>/gaps.json`, where the copy records its gaps, could
not be written. The alert names the `challenge` and the `first` sequence number. The message gives
the reason. A range that does not extend the copy's chain of seals raises `watch_published_mismatch`
instead.

1. Read the reason.
2. If `<data_dir>/gaps.json` could not be written, check the data directory's disk and
   permissions.
3. For any other reason, tell the owner, with the alert's message.

The alert resolves once the copy takes a range there, or the stream serves those instructions. It
also resolves when another range pages, or following ends.

### `watch_follow_failed`

Warning. No listed operator has served the stream for three polls and a whole round of the list. The
watcher tries each operator in `follow.operators` in turn. Check these:

- that the operator's API answers (`curl $OPERATOR/v1/health`);
- that its attestation names the ML-DSA-65 key id that the vault stores for its current signer
  epoch, or the `pq_key_id` that the config pins;
- that the vault's signer is the enclave that it serves
  (`cast call $VAULT 'checkpointSigner()(address)'`).

These commands print the vault's current signer epoch and that epoch's ML-DSA-65 key id:

```shell
epoch=$(cast call $VAULT 'signerEpoch()(uint64)')
cast call $VAULT 'signerPqAtEpoch(uint64)(bytes32)' "$epoch"
```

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

Warning. A signed head, or a version 2 answer or frame, could not be written to
`<data_dir>/evidence/heads.jsonl` or `answers.jsonl`. It stays queued and is written at the next
poll, and the alert resolves when it is.

A write may fail part way and not be able to be cut back. It then leaves a partial line. The partial
line is kept as a line of its own, and no head is written onto it. Check the data volume's free
space and permissions.

### `watch_inputs_false`

Critical. The vault holds a checkpoint whose input counters a contract contradicts, as the input
proof judges them. The fields name the `seq`, the signer `epoch`, the `source` and the `kind`, which
is `mismatch`, `stale` or `below`. The message names the counts and the contract.

1. Check that the watcher is not the one that is wrong. `engine replay --log $OPERATOR` checks each
   checkpoint's inputs digest against its own replay of the log. Then read the source's count from
   its contract, the one that the message names:

   ```shell
   cast call $CONTRACT 'inputCount()(uint256)' --rpc-url $RPC
   cast call $CONTRACT 'inputHashAt(uint256)(bytes32)' $COUNT --rpc-url $RPC
   ```

   `$COUNT` is the checkpoint's count that the message names.
2. **Treat it as an attack until shown otherwise.** The checkpoint commits to inputs that the chain
   does not hold. Follow step 3 of `watch_root_mismatch`.
3. A watcher configured to prove submits the proof itself, and pages `watch_proof_submitted`. Anyone
   else can submit the same proof to `InputProof`.

The alert resolves once a final block shows that the vault no longer holds the checkpoint, or that
a strike has struck its signer epoch.

### `watch_inputs_unjudged`

Warning. The watcher's copy holds the inputs digest that the vault stored for checkpoint `seq`, but
not the counts behind that digest. The watcher cannot judge the checkpoint's input counters, so it
keeps its progress at the checkpoint's block and reads the vault's events again from there at every
poll. The checkpoint settles on chain as usual. The copy keeps the counts beside every digest it holds, so this
alert means the watcher itself is at fault.

1. Restart the watcher. A start replays the copy and takes the counts again.
2. If the alert returns, keep the watcher's log and report it as a bug.

The alert resolves once the watcher holds the counts, or the posting is gone.

### `watch_proof_submitted`

Critical. A proof that the watcher submitted landed on chain. The fields name the signer `epoch`,
the `seq` and the strike's `transaction`. For an input proof, `contract` is `InputProof`, and
`source` and `kind` name the fault. The message says whether the proof claimed the epoch's
reward, and why not when it did not. It also says what the strike did: how many checkpoints it
struck, and whether it retired the vault's signer and paused withdrawals and distribution claims.

1. Read the strike's events, `EquivocationProven` or, for an input proof, `InputsProven`, and
   `CheckpointsStruck`:

   ```shell
   cast receipt <transaction> --rpc-url $RPC
   ```

   `<transaction>` is the alert's `transaction` field.
2. Follow [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck).
3. If the proof claimed the reward, the watcher collects it once the challenge window has passed,
   and logs that the reward is paid. Keep the watcher running until then.

### `watch_proof_failed`

Critical. The watcher holds a conflict for the signer `epoch` but has not proven it. When the
alert's `contract` is `InputProof`, it holds a checkpoint's false input counters instead. The
message gives one of these reasons:

- the strike would revert, and the message names the contract's error;
- every provider refused a transaction;
- a commitment or a strike used its nonce but did not take effect;
- a transaction waited five minutes behind an unused lower nonce, which a reorganisation can leave.
  The watcher keeps that transaction and does its work again at a free nonce;
- a commitment or a strike has not landed for five minutes;
- a reorganisation of the chain undid a strike;
- a read through the custody providers failed, for example because no majority agreed;
- a posted checkpoint's signed form could not be read.

Until a proof lands, withdrawals proven against the false checkpoint pay once the checkpoint is
settled.

1. Read the reason. `NotDisputeContract(address)` means that the vault does not name the configured
   `fault_proof` as a dispute contract, so check `prove.fault_proof`. `UnknownCheckpoint` from the
   input proof means that the vault no longer holds the checkpoint and the input proof kept no copy
   of it. A transaction that is refused or has not landed may lack ETH for gas, so check
   `watch_balance_low`.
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

### `watch_quote_false`

Critical. The log holds false quotes from one source for one market. Each lies more than its
tolerance outside both the watcher's record of the source and the source's published history. The
`market` and `source` fields name the market and the source.

The message gives how many quotes there are and the first and last `seq`. It also gives the latest
quote's mid, time and futures contract, with the record's range and the history's range. It ends
with the version of the rule set that judged that quote. When the config has a `[quotes.challenger]`
section, the watcher challenges each quote on `PriceVote` itself.

The watcher raises the alert at every poll while one such quote is neither challenged nor let go.
The alert resolves once the chain shows each of them challenged, from any account. A quote also
stops counting once a checkpoint that the vault holds over it is past its challenge window, and
once the watcher's copy no longer holds it.

Set the variables for the commands below. Run the `cast` calls from any host with an RPC provider
for the deployment's chain:

```shell
export RPC=https://...                    # one of the watcher's custody providers
export PRICE_VOTE=0x...                   # the watcher's quotes.price_vote
export USDC=$(cast call $PRICE_VOTE 'usdc()(address)' --rpc-url $RPC)
export ESCROW=$(cast call $PRICE_VOTE 'escrow()(address)' --rpc-url $RPC)
```

Each `cast call` prints an address.

1. Find each false quote in the watcher's log. For each quote, the watcher logs
   `the logged quote is false`, with its `seq`, `market`, `source` and `rules`. The message gives
   its mid, its time and its futures contract, if it has one.

   `rules` is the version of the rule set that judged the quote, which a challenge must name. The
   watcher logs the line again when another rule set judges the quote false. Use the latest line
   for each quote, by its `seq` and `source`.
2. Find the checkpoint that covers each quote. The watcher logs its `seq` as `covered`, and its
   `root`, in the line `the checkpoint that covers a quote outside the watcher's record` for the
   same `seq`. With no such line, no checkpoint that the watcher has agreed covers the quote yet,
   and the quote cannot be challenged until one does.
3. Check that the rule set that judged the quote still applies. This call prints the current rule
   set's version:

   ```shell
   cast call $PRICE_VOTE 'rulesVersion()(uint256)' --rpc-url $RPC
   ```

   If it prints a number other than the quote's `rules` from step 1, do not challenge the quote.
   The watcher judges it again under the current rule set. It logs a new
   `the logged quote is false` line for the quote if the quote is still false. Start again from
   step 1 with that line.
4. If the watcher has no challenger, or its challenge has not landed, challenge the quote from any
   funded account before the checkpoint's window closes:

   ```shell
   RULES=<rules>
   BOND=$(cast call $ESCROW 'bondOf(uint8)(uint256)' 1 --json --rpc-url $RPC | jq -r '.[0]')
   cast send $USDC 'approve(address,uint256)' $PRICE_VOTE $BOND --rpc-url $RPC --account <account>
   cast send $PRICE_VOTE 'challenge(uint64,(uint64,uint32,string,string,uint64,string),uint256,uint256)' \
     <checkpoint> '(<seq>,<market>,"<source>","<mid>",<ts>,"<contract>")' $RULES $BOND \
     --rpc-url $RPC --account <account>
   ```

   `<rules>` is the quote's `rules` from step 1, and `<checkpoint>` is the covering checkpoint's
   `seq` from step 2. The quote's fields are the ones that step 1 found. Write the mid exactly as
   the message writes it, and leave `<contract>` empty for a quote with no futures contract. The
   account must hold the bond in USDC, and ether for gas.

   Each `cast send` prints a receipt whose `status` is `1 (success)`. If the challenge reverts with
   `AlreadyChallenged` or `AlreadyDecided`, the quote has been challenged already.

   If it reverts with `RulesChanged`, another rule set applied by the time it landed. Start again
   from step 1. If it reverts with `BondAboveMax`, the bond rose above the one you read. Run the
   whole block again, including the approval.

   **Changes the live system.** These are transactions, and the owner must approve them.
5. Tell the operator. Check the trading server's feeds for the source, as
   [Find what is down](feed-and-custody-failures.md#find-what-is-down) describes.

**How to tell it is resolved.** For each quote, the watcher logs
`the false quote is challenged in the checkpoint`, with its `seq` and the `checkpoint`. The alert
resolves at the poll after the last of them.

### `watch_quote_challenge_refused`

Warning. The chain rejects the watcher's challenge of one or more false quotes from one source for
one market, or the providers reject its broadcast. The `market` and `source` fields name the
quotes, and the message names their `seq`. The alert stands only while the current poll reads a
rejection.

The message for a rejected challenge gives the challenger's USDC and the price bond, in base units,
which are millionths of a USDC. The chain also rejects a challenge of a quote that another account
has challenged already, or that a vote has decided. The message for a rejected broadcast gives each
provider's reason, such as funds too low for gas.

The chain also rejects a challenge when another rule set applies, or when the price bond has risen
above the one the watcher read. That rejection raises no alert. After a new rule set, the watcher
judges the quote again at the next poll. After a bond rise, the next poll approves the higher bond
and challenges again.

Set `RPC`, `PRICE_VOTE`, `USDC` and `ESCROW` as [`watch_quote_false`](#watch_quote_false) describes.

1. Read the challenger's balance, the bond and any credit that the bond escrow holds for the
   challenger:

   ```shell
   cast call $USDC 'balanceOf(address)(uint256)' <challenger> --rpc-url $RPC
   cast call $ESCROW 'bondOf(uint8)(uint256)' 1 --rpc-url $RPC
   cast call $ESCROW 'claimable(address)(uint256)' <challenger> --rpc-url $RPC
   ```

   Each call prints an amount in base units. `<challenger>` is the address that the watcher logs at
   the start, in `the watcher checks the log's venue quotes`.
2. If the escrow holds a credit, pay it out to the challenger:

   ```shell
   cast send $ESCROW 'claim(address)' <challenger> --rpc-url $RPC --account <account>
   ```

   `<account>` is any funded account. The credit goes to the challenger whoever sends the call. The
   receipt's `status` is `1 (success)`, and the challenger's balance rises by the credit.

   **Changes the live system.** This is a transaction, and the owner must approve it.
3. If the balance is still below the bond, send the challenger USDC for the bond, and ether for gas:

   ```shell
   cast send $USDC 'transfer(address,uint256)' <challenger> <amount> --rpc-url $RPC --account <funder>
   cast send <challenger> --value 0.05ether --rpc-url $RPC --account <funder>
   ```

   `<amount>` is the bond less the balance, in base units.

   **Changes the live system.** These are transactions, and the owner must approve them.
4. Check that the covering checkpoint is still inside its challenge window. This call prints the
   Unix time in seconds from which the checkpoint is past its window:

   ```shell
   cast call $(cast call $PRICE_VOTE 'store()(address)' --rpc-url $RPC) 'payableFrom(uint64)(uint256)' <checkpoint> --rpc-url $RPC
   ```

   `<checkpoint>` is the covering checkpoint's `seq`, as step 2 of
   [`watch_quote_false`](#watch_quote_false) finds it. Compare the time with `date +%s`. The watcher
   tries again at each poll.

**How to tell it is resolved.** The alert resolves once the watcher's challenge lands, once the
chain shows each quote challenged by any account, or once the watcher lets the quotes go.

### `watch_quote_challenger_held`

Warning. A transaction that the price challenger signed has held back every new challenge for ten
minutes or more. The chain has not used the transaction's nonce, and the watcher sends no
challenge until it does. The `account` field names the challenger, and the message gives the nonce
and how long it has waited.

Set `RPC` as [`watch_quote_false`](#watch_quote_false) describes.

1. Read the account's balance and mined nonce:

   ```shell
   cast balance <account> --rpc-url $RPC
   cast nonce <account> --rpc-url $RPC
   ```

   The first prints the balance in wei. The second prints the next nonce the chain expects.
2. If the balance is low, send the account ether for gas. The watcher sends the transaction again
   every 30 seconds, and signs it again with higher fees once the gas price passes its fee cap.

   **Changes the live system.** This is a transaction, and the owner must approve it.
3. If `cast nonce` printed a lower nonce than the alert's, a transaction below the waiting one is
   missing. A reorganisation of the chain can undo a transaction after the watcher has let it go.
   The watcher fills each missing nonce with a transfer of nothing, and logs this line with the
   `nonce` field:

   ```text
   a nonce below the challenger's kept transactions that nothing holds is filled with a transfer of nothing
   ```

   If the log says instead that the challenger's balance pays for no transfer to fill a nonce, fund
   the account as step 2 describes.
4. Otherwise, find each provider's reason for rejecting the transaction. Search the watcher's log
   for the line below, with the alert's nonce in its `nonce` field:

   ```text
   every provider refuses the challenger's kept transaction
   ```

   A reason that names the balance or the fees is fixed by step 2. A waiting challenge's rejection
   also raises [`watch_quote_challenge_refused`](#watch_quote_challenge_refused), whose steps apply.
5. Tell the owner if the providers reject the transaction for any other reason, or if the alert
   still stands an hour after the account is funded. Give the alert's message and the log lines.
   Do not move `nonces.json` aside while the watcher runs, or while the chain has not passed its
   nonces.

**How to tell it is resolved.** The alert resolves once the chain uses the nonce, and the watcher
logs `no transaction the challenger signed holds back its challenges`.

### `watch_quote_rules_unread`

Warning. The watcher has not read the current rule set of the `PriceVote` contract that the
`contract` field names for three polls in a row. Until it reads it, the watcher checks and
challenges no quote. The quotes wait, and the watcher checks them once it reads the rule set. The
message gives the read's error.

Set `RPC` as [`watch_quote_false`](#watch_quote_false) describes.

1. Check that `quotes.price_vote` names the deployment's `PriceVote`. This call prints the rule
   set's version, a number of 1 or more:

   ```shell
   cast call <contract> 'rulesVersion()(uint256)' --rpc-url $RPC
   ```

   An error, or empty output, means the address holds no `PriceVote`. Correct `quotes.price_vote`,
   and restart the watcher.
2. If the call answers, check the watcher's custody providers, as
   [Feed and custody failures](feed-and-custody-failures.md) describes.

**How to tell it is resolved.** The watcher logs `the price vote's current rule set reads`, and the
alert resolves.

### `watch_quotes_dropped`

Warning. In the last poll the watcher let go quotes from one source for one market that lie outside
its record. It already stores as many such quotes as it may. The `market` and `source` fields name
them, and the message gives how many. A false quote among those let go is neither paged nor
challenged. The watcher stores the quotes furthest outside its record, and the quotes that both
checks found false or that a challenge protects.

Many quotes outside the record at once mean one of two things. Either the watcher's own record of
the source has gone wrong, or the log holds many quotes the source did not show. A quote let go
under the limit of 10,000 in all may name a source other than the one that fills the list.

1. Check the watcher's own connection to the source. Look in the watcher's log for
   `venue_feed_down`, `venue_symbol_silent` or `venue_stale` naming the source. If one is open,
   follow [The feed alerts are the watcher's own](#quote-checks), and fix the watcher's key or plan.
2. If the connection is healthy, read how far the quotes lie from the record:

   ```shell
   curl -s http://<metrics listen>/metrics | grep 'engine_watch_quote_largest_difference_bps{market="<market>"}'
   ```

   `<metrics listen>` is the watcher's `[metrics].listen`. A distance far past the tolerance on a
   healthy connection means the log holds quotes the source did not show.
3. In that case, tell the operator and the owner at once. Each `watch_quote_false` that follows
   names quotes that both checks found false. Challenge them by hand if the watcher has no
   challenger, as [`watch_quote_false`](#watch_quote_false) describes.

**How to tell it is resolved.** The alert resolves at the first poll that lets go no quote from the
source for the market.

### `watch_source_unchecked`

Warning. The log holds quotes from a source that the watcher does not record, so the watcher cannot
check them. The `market` and `source` fields name the market and the source. Past the 64 sources
that the watcher names, and for a market that no listing or record names, both fields are `other`.

1. Check that the watcher's `quotes.node_config` is the current release's published config. Download
   the current release's files, and compare:

   ```shell
   gh release download v<version> --repo monkey-trading/engine --dir <release>
   diff <release>/production.toml <the file that quotes.node_config names>
   ```

   No output means the files are the same. Otherwise replace the watcher's file with the release's,
   and restart the watcher.
2. Check that `[quotes.keys]` gives a key for each connection that names one. The watcher logs each
   connection that it does not open at the start, in `the watcher checks the log's venue quotes`.

**How to tell it is resolved.** The alert resolves ten minutes after the last quote from the source
that the watcher could not check.

### `replay_states_stalled`

Warning. Before each dispute poll, at most every five seconds, the watcher reads its copy from where
it last read, and stores the engine's state at each checkpoint. Its moves replay from those states.
Ten reads in a row failed. The message names the reason, such as a segment of the copy that cannot
be read, or a missing instruction.

Until a read succeeds, each move replays from the newest state stored before it, which falls
further behind as the copy grows. A move can then come late.

1. Check that `<data_dir>/copy` is readable and that its disk has room.
2. Check `watch_follow_failed` and the copy's alerts, which say why the copy itself stopped.
3. **Do not restart a watcher that holds games.** A restart replays the whole copy twice before the
   watcher moves again, and loses every game whose move falls due meanwhile, as
   [Replay disputes](#replay-disputes) describes. Restart it only once its games have ended.

The alert resolves at the next read that succeeds. If it has not resolved within 30 minutes while
the watcher holds games, tell the owner, with the message and the games' next deadlines.

### `watch_stopped`

Critical. The watcher stopped, so the vault is no longer watched. The message gives the cause. Start
it again. If it stops at once, read its error.

### `watch_submit_unwritable`

Warning. The watcher verified an answer that a client submitted, but the client's file is full, is
locked by another process, or cannot be written. The route answers 503 until it can write again.

1. Read the alert's detail. `the client's file is full` means the file reached `max_file_bytes`.
2. Check the file's permissions and the disk's free space.
3. For a full file, check that the `read` field of `<data_dir>/client.json` equals the file's length,
   so that the poll has read every line. Then empty the file in place while holding its lock:

   ```shell
   flock <file> truncate -s 0 <file>
   ```

   Here `<file>` is the `answers` path of `[prove.client]`.
4. Another process may hold the lock. Find it with `lsof <file>`.

The route stops raising the alert once it can store records again. The episode ends after
`alerts.episode_quiet` passes with no new alert.

### `watch_submit_saturated`

Warning. A limit that all clients of the route share is used up, so the route rejects every client until
it refills. The limits are the bytes of records, the chain calls, the stored records and the queue of
checks.

The alert also fires when the poll does not check a submission within 30 seconds. That happens when
the providers answer slowly, so that one poll takes longer than that.

1. Read the alert's detail to see which limit, or whether the poll was slow. For a slow poll, check
   the providers' latency, and skip the steps about addresses.
2. Look at the proxy's or the host's connection logs for addresses that send many requests. The route
   logs nothing about submitters at the `info` level.
3. Block the addresses at the proxy. Raise `stored_per_minute` or `chain_reads_per_minute` only if the
   poll can read the records, which the watcher checks.

The alert stops when the limit refills.

### `watch_submit_connections_full`

Warning. All 256 connections to the route are open, so it closes new ones. Look at the proxy's or the
host's connection table for a client that holds many connections, and block it. Each address may hold
8 connections, so the cause is several addresses.

### `watch_submit_accept_failed`

Warning. The route cannot accept connections, as when the host is out of file descriptors. Raise the
limit with `ulimit -n`, or free descriptors, and restart the watcher if the alert does not stop.

### `watch_submit_proxy_refused`

Warning. A connection from a range in `proxy_protocol.trusted` has no valid PROXY protocol version 2
header. Check that the proxy sends version 2 headers, and that the listed ranges are the proxy's.

### `watch_submit_certificate_expiring`

Warning. The certificate that the route serves has fewer than 14 days left, or has expired. Replace the
files named by `certificate` and `key` with a renewed certificate, and restart the watcher.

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

- check the input counters without `input_proof` in its config;
- check the venue quotes without `[quotes]` in its config, or those logged before it started;
- challenge a false quote without `[quotes.challenger]` in its config;
- prove a replay dispute's last step on a machine other than its own;
- prove a version 2 answer or frame at a `seq` where it holds no other signed record of that epoch;
- hold a version 1 answer or frame as evidence, since it names no history;
- check a head older than the latest that `LogHeads` holds;
- check a head that the copy has passed by more than 65,536 commands, which it no longer retains.

A watcher's check of checkpoints and heads can be wrong in one direction only. It can miss a fault,
but it never makes one up, since each page names the posted value and the copy's value at one
`seq`.

The quote check is different. A quote that both of the watcher's checks find outside its tolerance
can still be judged inside by the vote, and the watcher's challenge then loses its bond.

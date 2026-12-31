<!-- prose-check -->
# Withdrawal stalls and `checkpoint_backlog`

Use this runbook when an account's withdrawal is not being paid, when `engine_withdrawals_paused`
reads 1, or when one of the alerts in [Find the cause](#find-the-cause) fires. The trading server
does not pay a withdrawal itself. It approves the withdrawal, and once a checkpoint that covers the
approval is final on chain, it signs an authorisation. The vault then pays whoever submits that
authorisation.

- [Find the cause](#find-the-cause)
- [The vault is paused or has no signer](#the-vault-is-paused-or-has-no-signer)
- [Collateral does not reconcile](#collateral-does-not-reconcile)
- [Checkpoints are held](#checkpoints-are-held)
- [`checkpoint_backlog`](#checkpoint_backlog)
- [Posting fails](#posting-fails)
- [The log check before withdrawals](#the-log-check-before-withdrawals)
- [The trading server has stopped](#the-trading-server-has-stopped)
- [How a withdrawal moves](#how-a-withdrawal-moves)

Withdrawals therefore stall in three cases. No checkpoint can be posted or become final. The trading
server holds back its signature because its books and the vault disagree. Or the vault itself is
paused. Trading continues in every one of these cases.

The steps use the shell variables that [Variables](reference.md#variables) sets up. Commands and
their output call a running trading server a node.

## Find the cause

Use this procedure first, whenever a withdrawal seems stuck.

1. Read the trading server's withdrawal gate and its last checkpoint:

   ```shell
   curl -s http://<metrics host>:9464/metrics | grep -E '^engine_(withdrawals_paused|withdrawals_verdict_seq|last_checkpoint_timestamp_seconds) '
   ```

   `<metrics host>` is the address of the trading server's metrics listener. The command prints
   three lines. `engine_withdrawals_paused 0` means that authorisations are being signed.

2. Read the vault's latest checkpoint, at the latest block and at the `finalized` block:

   ```shell
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC --block finalized
   ```

   The first number is the sequence number of the last posted checkpoint. The second is the last one
   that is final.

3. Read the vault's signing key and its pause:

   ```shell
   cast call $VAULT 'checkpointSigner()(address)' --rpc-url $RPC
   cast call $VAULT 'withdrawalsPaused()(bool)' --rpc-url $RPC
   ```

   A signing key of `0x0000000000000000000000000000000000000000` means that the guardian retired it.
   `true` means that withdrawals are paused.

4. Find what you see in the table, together with the open alerts, and go to the section it names.

| What you see | What it means | Where to go |
| --- | --- | --- |
| `engine_withdrawals_paused 1` just after a start | The first reconciliation has not run yet. | Wait a few minutes, then read the metric again. |
| `engine_withdrawals_paused 0`, and the account is still waiting | This is a normal wait, or the account's authorisation expired unclaimed. | [How long a withdrawal takes](#how-long-a-withdrawal-takes). An expired authorisation is signed again only when the account asks for it. |
| `vault_withdrawals_halted` | The vault rejects withdrawals, because it is paused or has no signing key. | [The vault is paused or has no signer](#the-vault-is-paused-or-has-no-signer) |
| `collateral_pending_deposits` | The checkpoint's deposit coverage is not yet proven. | [Collateral does not reconcile](#collateral-does-not-reconcile) |
| `collateral_mismatch` | The books and the vault disagree. | [Collateral does not reconcile](#collateral-does-not-reconcile) |
| `checkpoint_withheld` | The trading server is not signing or posting a checkpoint. The alert's `cause` field says why. | [Checkpoints are held](#checkpoints-are-held) |
| `checkpoint_backlog` | No checkpoint has become final for too long, or the posting queue is full. | [`checkpoint_backlog`](#checkpoint_backlog) |
| `checkpoint_post_failed` | A post failed, and it is retried every `checkpoints.retry_interval`. | [Posting fails](#posting-fails) |
| `checkpoint_conflict` or `vault_exit_started` | The trading server has stopped itself. | [The trading server has stopped](#the-trading-server-has-stopped) |
| `custody_deposits_stalled`, `custody_finality_stalled`, `custody_head_stale` or `custody_rpc_quorum_lost` | Reads of the chain are failing or lagging. | [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers) |
| Clients receive `payout_unavailable` | New withdrawals are rejected while the gate is paused. | The row for the alert that is open. |
| The account's payouts endpoint names a `check` | The approval is waiting for a log check. | [The log check before withdrawals](#the-log-check-before-withdrawals) |
| The vault rejects the account's withdrawal with `ChallengeWindowOpen` or `YoungCheckpointCapReached` | This is a normal wait. Its checkpoint's challenge window has not passed, or payments against young checkpoints have taken their cap. | [How long a withdrawal takes](#how-long-a-withdrawal-takes) |
| `log_check_pending` | No member has verified the checkpoint that the operator's log check names. | [The log check before withdrawals](#the-log-check-before-withdrawals) |

## The vault is paused or has no signer

Use this procedure when `vault_withdrawals_halted` fires. The trading server signs no authorisation,
neither a first one nor a reissued one, while the alert is open. The alert's `cause` field names one
of two causes.

### The cause is `paused`

The guardian or the timelock has paused withdrawals. A pause by the guardian lasts seven days, and
the guardian cannot extend its own pause. A pause by the timelock lasts until the timelock lifts it.
Checkpoints continue to be posted during either pause.

1. Find out who paused withdrawals, and why, before you do anything else. Read when the pause ends:

   ```shell
   cast call $VAULT 'withdrawalsPausedUntil()(uint256)' --rpc-url $RPC
   ```

   The command prints the Unix time, in seconds, at which the pause ends. The value
   `115792089237316195423570985008687907853269984665640564039457584007913129639935` means that the
   timelock paused withdrawals, and that the pause lasts until the timelock lifts it.

2. To lift the pause before it ends, have the timelock call `setPauses(false,false)`, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes.

   **Changes the live system.** The owner must approve this timelock call.

**How to tell it is resolved.** The alert resolves when the pause ends, or when the timelock lifts
it.

### The cause is `signer_retired`

The guardian has cleared the vault's signing key. The vault accepts no checkpoint, so the trading
server signs none and raises `checkpoint_withheld` with the cause `signer_retired`. The trading
server keeps sequencing instructions.

1. Have the timelock install a signing key, as [New keys](key-recovery.md#new-keys) describes. To
   install the same trading server's key again, the timelock calls
   `setSigner(<address>, <PQ key id>)`, where `<address>` and `<PQ key id>` are that key's pair,
   whose blob the key store already holds.

   **Changes the live system.** The owner must approve this timelock call.

   **If the timelock installs any other key, the running trading server stops with
   `checkpoint_conflict`.**

**How to tell it is resolved.** The alert resolves once the timelock's call is final and the vault
names a signing key.

## Collateral does not reconcile

Use this procedure when `collateral_pending_deposits`, `collateral_mismatch` or `collateral_surplus`
fires. The trading server compares the vault with the ledger of the last finalised checkpoint. When
the two differ, it pauses withdrawals, but trading continues. Each alert's message names the case.

### `collateral_pending_deposits`

This Warning means that the finalised checkpoint covers deposits for which no canonical receipts
have been sequenced. Checkpoints continue to be signed, and a newer checkpoint whose deposit prefix
is proven clears the alert.

1. If the alert persists, check whether a deposit scan has stopped. Look for
   `custody_deposits_lagging` and `custody_deposits_stalled`, and follow
   [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers) if either is open.

### `collateral_mismatch` naming "still uncredited after the catch-up deadline"

A deposit that the vault holds has not been credited within `custody.evm.stall_critical_after`.

1. If the chain is not healthy, fix the chain reads first, as
   [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers) describes.
2. If the chain is healthy and the alert fires within minutes of an ordinary deposit, the deadline
   is too short. It must exceed the credit tag's lag, plus one finality delay, plus the wait for the
   next checkpoint. The deadline is a configuration value, so the fix is a new release, as
   [Deploy and rollback](deploy-and-rollback.md) describes. Until that release runs, withdrawals
   pause while each deposit waits.

### `collateral_mismatch` naming "paid more in distributions than the engine allocated"

The vault has paid stakers more than the engine's ledger allocated.

1. Stop, and call the owner.

### `collateral_mismatch` naming "holds less USDC than the ledger requires, or its deposits or payments differ"

1. Read the vault's totals and its USDC balance, so that you can compare them with the log:

   ```shell
   cast call $VAULT 'totalDeposited()(uint256)' --rpc-url $RPC
   cast call $VAULT 'totalWithdrawn()(uint256)' --rpc-url $RPC
   cast call $VAULT 'distributionsPaid()(uint256)' --rpc-url $RPC
   cast call $USDC 'balanceOf(address)(uint256)' $VAULT --rpc-url $RPC
   ```

   Each command prints an amount in USDC base units, of which there are 1,000,000 to one USDC.

2. Make every market reduce-only, as [Make markets reduce-only](reduce-only.md) describes.

   **A shortfall is a possible loss of funds or a fault in the books. Do not try to repair it.**

3. Keep the log and the console output, as
   [Keep the evidence](incident-response.md#keep-the-evidence) describes, and call the owner.
   [Funds may be at risk](incident-response.md#funds-may-be-at-risk) covers what the owner may
   decide, such as a guardian pause or the exit.

### `collateral_surplus`

This Warning means that the vault holds USDC that no deposit brought in. Nothing is paused.

1. Anyone may book the surplus as house capital, the capital of the account that takes the other side
   of every trade:

   ```shell
   cast send $VAULT 'bookSurplus()' --rpc-url $RPC --account <account>
   ```

   `<account>` is any Foundry keystore account that can pay for gas.

   **Changes the live system.** The owner must approve this contract call, because it creates house
   capital. A surplus below 10 USDC reverts with `NoSurplus`, and must be topped up to at least 10
   USDC first.

**How to tell it is resolved.** Each alert resolves once a reconciliation finds the vault and the
ledger in agreement. `engine_withdrawals_paused` then reads 0.

## Checkpoints are held

Use this procedure when `checkpoint_withheld` fires. The Warning opens one episode for each `cause`,
and each episode resolves when its hold clears.

| `cause` | What it means | What to do |
| --- | --- | --- |
| `collateral` | No checkpoint was signed at the sequence number in the message, because collateral is not yet validated or has diverged. | Follow the `collateral_mismatch` cases in [Collateral does not reconcile](#collateral-does-not-reconcile). |
| `custody_prefix` | The custody prefix is waiting for a canonical scan. Or a deposit was reversed, and the next finalised custody frontier has not yet applied. That frontier is the point to which the vault's deposits are proven final. | Follow [`collateral_pending_deposits`](#collateral_pending_deposits). After `deposit_reversed`, the hold clears at the next finalised frontier. If it does not, follow the `custody_deposits_stalled` and `custody_finality_stalled` rows in [Find the cause](#find-the-cause). |
| `inputs` | A proof against the checkpoint's counts of the chain's events could strike the checkpoint. The alert's message gives the reason. | Follow [The cause is `inputs`](#the-cause-is-inputs). |
| `points` | The checkpoint's prefix points cannot be computed, because the trading server holds no prefix at the checkpoint's parent. Critical `checkpoint_points_unavailable` fires with it, and the trading server keeps sequencing. | Tell the owner, and do not restart the trading server until told. See `checkpoint_points_unavailable` in [Alerts](alerts.md). |
| `post_diverged` | A checkpoint is not posted while the reconciliation has diverged. | Follow the `collateral_mismatch` cases in [Collateral does not reconcile](#collateral-does-not-reconcile). |
| `signer_retired` | The vault's signing key has been retired. | Follow [The cause is `signer_retired`](#the-cause-is-signer_retired). |

### The cause is `inputs`

Use this procedure when `checkpoint_withheld` fires with cause `inputs`. The trading server keeps
sequencing, and withdrawals wait for the next checkpoint.

The trading server mirrors events from six contracts. They are the vault, the staking contract, the
registry, the operator schedule, the parameter vote and the fault proof. Each of these contracts
keeps its own count of the events that it has emitted. Each checkpoint commits how many of each
contract's events the trading server's state has consumed.

The vault names an input proof contract, `InputProof`, among its dispute contracts. Anyone can
submit a proof to it against a checkpoint that leaves out an event emitted more than the allowed lag
before the checkpoint's timestamp. The allowed lag is fixed when the input proof is deployed. Its
proposed launch value is 12 hours.

A valid proof strikes the checkpoint's signer epoch, as
[A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes. It also slashes
the self-bond of the member whose turn the checkpoint names. The input proof holds half of the bond
for the member's appeal and pays the prover the rest. The trading server therefore signs no
checkpoint that such a proof could strike.

**Do not remove `[checkpoints] input_proof` from a release to clear the hold.** The input proof
remains one of the vault's dispute contracts. Anyone could therefore still strike a checkpoint that
the trading server signs without the hold.

**How to tell it is resolved.** The alert resolves when the trading server next signs a checkpoint.
`latestSeq()` then rises, as step 2 of [Find the cause](#find-the-cause) shows.

**When to escalate.** Call the owner if the hold lasts for hours, except during a move to a new
vault. The vault refuses deposits once no checkpoint has been posted for a day. Once none has been
posted for 14 days, its exit period, anyone can start the vault's permanent exit.

The alert's message ends with the reason for the hold. Find the reason below, and follow its steps.

#### "the carried stakes are mirrored again"

The log's genesis carried another log's state. The trading server is mirroring the staking
contract's events again, from the contract's deployment. Until it finishes, its stakes trail the
staking contract's count of events.

1. Expect this hold after a move to a new vault, as step 11 of
   [Move to a new vault](vault-move.md#11-run-d) describes. The hold clears once this command prints
   `null`:

   ```shell
   curl -sf $API/v1/monkey | jq .staking.remirror
   ```

2. If the catch-up stops, follow
   [The carried genesis holds or is refused](vault-move.md#the-carried-genesis-holds-or-is-refused).

#### "the log records no input counters yet"

The log has not yet recorded each contract's starting count of its events, which every checkpoint
commits. The hold applies whether or not the configuration names the input proof. An input proof
reads a checkpoint with no counts as one that has consumed nothing.

The custody watcher records the counts at the first poll at which they line up with what the log
has consumed. When that happens depends on the log:

- A fresh log records them from zero, before the staking scan's first window. The scan reads
  nothing until the log has recorded them.
- On a fresh log, a contract may have emitted events before the scan's start block. The counts
  then wait for the scan's first completed window instead.
- A carried genesis records them at the source log's frontier, before its stakes are mirrored
  again.
- A log that mirrored events before it could count them waits for the next completed window that
  covers those events.

The custody watcher also waits for two more conditions. With staking configured, the staking
configuration must be recorded. Every deposit above the finalised frontier must also carry its
vault event.

1. On a first deployment, expect this hold until step 9 of
   [First deployment](deploy-and-rollback.md#first-deployment) has recorded the staking
   configuration.
2. Otherwise, look for `custody_chain_inconsistent`, `custody_rpc_failed` or
   `custody_chain_unsettled` with the field `stage` set to `input_counters`. The staking mirror goes
   on while they are open. On a fresh log, the staking scan waits for the counts instead.
3. If the message of `custody_chain_inconsistent` says `the engine refused the input counters`,
   call the owner with the engine's reason. For any other message, follow
   [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers).

#### "the contracts the input proof resolves are not read yet"

The configuration names the input proof. The custody watcher has not yet read which contract the
input proof checks for each kind of event. The watcher reads them at its first poll after a start,
and every 10 minutes after that.

1. Wait for the custody watcher's first poll, which clears the hold.
2. If the hold lasts, look for Warning `input_sources_unread`, and follow
   [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers).

#### "the contracts the input proof resolves were last read <n>s ago"

For more than 30 minutes, the custody watcher has not managed to read which contract the input
proof checks for each kind of event. The list that it last read may therefore be out of date. One
of two kinds of alert says why:

- Warning `input_sources_unread` fires when that read itself fails.
- The custody watcher's own alerts fire when its poll fails before that read. The poll can fail at
  its reads of the chain's identity, finality or withdrawal finality. It can also find that the
  withdrawal-finality tag names no block.

1. For either kind of alert, follow
   [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers). The hold clears at
   the next read that succeeds.

#### "the input proof can prove the <source>'s events at <contract>, which the configuration does not name"

The input proof checks `<contract>`'s count of its events. The configuration names no contract for
that kind of event, or names another one. Critical `input_source_unconfigured` fires with the hold.

1. Call the owner with the source and the contract.

Before the log records its counts, a restart under a configuration that names the contract clears
the hold. After that, the log does not count the contract, and only a new log recovers.

#### "the input proof can prove the <source>'s events at <contract>, which the log does not count"

The configuration names `<contract>`, but the log recorded its starting counts without that
contract. That happens when the contract answered no count at the time. Critical
`input_source_uncounted` fires with the hold.

1. Call the owner with the source and the contract.

A restart does not clear the hold, because the log keeps the counts that it recorded. Only a new
log recovers.

#### "a counted source may hold an event from <time> s unconsumed"

An event emitted after `<time>` may not yet be in the log. `<time>` is a Unix time, in seconds. It
lies more than the allowed lag, less 10 minutes, before the checkpoint's timestamp. It is the
oldest of three times:

- the time of the newest block that the staking scan has completed;
- the time of the oldest deposit whose id the vault's count has not yet passed, final or not;
- the time of the block that the deposit scan has read through, which reads 0 from a start until
  the scan's first read.

1. A `<time>` of 0 just after a start clears at the deposit watcher's first poll.
2. Otherwise, find from the open alerts why the scan or finality has fallen behind:
   - For `mirrored_input_refused`, `staking_rejected` or `election_rejected`, call the owner. The
     staking mirror holds behind the refused event.
   - `custody_finality_stalled` means that the chain's finality has stalled.
   - For any other custody alert, follow
     [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers).

## `checkpoint_backlog`

Use this procedure when `checkpoint_backlog` fires. The trading server keeps sequencing, and
approvals wait for the next checkpoint. The Warning's message names one of two cases:

- **"none has become final for …"**. A checkpoint has been held back, waiting for the previous one
  to become final, for longer than `custody.evm.finality_stalled_after`. No checkpoint has become
  final in that time. That limit is 30 minutes in the production template. A normal wait is about
  one finality delay, so either the chain or a post is stuck.
- **"the posting queue is full"**. Checkpoints are being signed faster than they can be posted.

Work through the steps in order.

1. Check that the chain's `finalized` block is advancing. Run the command twice, a few minutes
   apart:

   ```shell
   cast block finalized --rpc-url $RPC
   ```

   The block number must rise. If it does not, `custody_finality_stalled` fires too. The problem is
   then the chain or the provider quorum, not the trading server. Query another provider.

2. Check whether the last posted checkpoint is on chain. Compare `latestSeq()` at the latest block
   with `latestSeq()` at the `finalized` block, using the commands in step 2 of
   [Find the cause](#find-the-cause).

   The latest block being one checkpoint ahead of the `finalized` block is a normal wait. The latest
   block may hold the trading server's newest signed checkpoint while that checkpoint is not yet
   final. The post has then been mined, and the chain has not yet finalised it.

3. If `latestSeq()` at the latest block is behind the trading server's newest signed checkpoint,
   check whether the relayer's transaction is waiting to be mined:

   ```shell
   cast nonce <relayer> --block pending --rpc-url $RPC
   cast nonce <relayer> --block latest --rpc-url $RPC
   ```

   `<relayer>` is the address in `checkpoints.relayer`. A pending nonce above the latest nonce means
   that a transaction is waiting in the pool. `checkpoint_post_failed` carries the trading server's
   reason. The usual causes are a relayer with no gas, which you fund, an endpoint that is down, as
   [Checkpoint endpoint](feed-and-custody-failures.md#checkpoint-endpoint) describes, or a fee that
   is too low.

4. If the fee is too low, speed the transaction up at the endpoint. The trading server sends no fee
   increase and no cancellation. It pauses posting and waits for you. Send the same transaction
   again, with the same recipient, data and nonce, and a higher fee.

   **Changes the live system.** The owner must approve this transaction, because it spends the
   relayer's funds.

   **Do not replace the transaction with a different one, such as a zero-value transfer to cancel
   it. The trading server rejects a nonce that any transaction other than its own call has used.**

**How to tell it is resolved.** The alert resolves when the vault accepts the next signed
checkpoint.

## Posting fails

Use this procedure when `checkpoint_post_failed` fires. A post failed, and the trading server
retries it every `checkpoints.retry_interval`. The checkpoint stays queued, and signing continues.

1. Read the reason in the alert's message, and act on it:

   - **A transport or send error.** The checkpoint endpoint is down, or the relayer cannot pay.
     Follow [Checkpoint endpoint](feed-and-custody-failures.md#checkpoint-endpoint).
   - **A conflicting posted root or signing key, or a vault checkpoint that this trading server did
     not sign.** The first time, the trading server retries the post as a failed one, because a
     single read can be torn across a block that the endpoint is still mining. If the next retry's
     fresh read shows the same conflict, the trading server stops with `checkpoint_conflict`. Follow
     [The trading server has stopped](#the-trading-server-has-stopped).
   - **Pending work at the relayer that is not the trading server's, or a nonce that another
     transaction has used.** Posting pauses until you act. Follow step 4 of
     [`checkpoint_backlog`](#checkpoint_backlog).
   - **A revert with `IntervalTooLong`.** The checkpoint covers more instructions than the store's
     interval cap after its parent, so the checkpoint that closed an interval was never written or
     never posted. The store refuses every later checkpoint over that parent, and no checkpoint
     posts until the missing link is rebuilt. Withdrawals and claims wait meanwhile. Tell the owner
     at once.
   - **A revert with `StampOutOfBounds`, `StampBeforeParent` or `EpochNotCurrent`.** The checkpoint
     store rejected the checkpoint's timestamp or epoch.
     - **`StampOutOfBounds`** names the checkpoint's timestamp, in milliseconds, and the block's
       time, in seconds. The timestamp lies more than `stampTolerance()` seconds from it.
       - **A timestamp behind block time** follows a post held back that long, as by an unfunded
         relayer or a stalled endpoint. A checkpoint that covers exactly the interval cap is exempt.
         Once the finalized block is past the timestamp by more than the tolerance, the trading
         server supersedes any other checkpoint with Warning `checkpoint_superseded`.

         The superseded checkpoint may follow the last final checkpoint directly, or through
         checkpoints that each cover exactly the interval cap. The next checkpoint is then signed
         over the newest link of the chain counted from its parent, if there is one. Otherwise it is
         signed over the superseded checkpoint's parent. Fix what held the post, and wait for that.

         A handover's or a shutdown's final checkpoint is signed at once, and posted only once its
         parent is final. When finality is slower than the tolerance, it can therefore be
         superseded this way. Its successor's first checkpoint then waits for the next to be signed
         and posted.
       - **A timestamp ahead of block time** means that the chain's clock or the trading server's
         trusted time is wrong. Compare the latest block's time with the time that `/v1/status`
         reports, and tell the owner.
     - **`EpochNotCurrent`** follows a change of signing key. The trading server supersedes the
       checkpoint the same way once the change is final.
     - **`StampBeforeParent`** should not occur, as each checkpoint's timestamp is that of its last
       command. Tell the owner.
   - **A post that fails with "already holds 16 superseded calls".** The trading server reserves a
     relayer nonce for each checkpoint post. It keeps the calls of superseded checkpoints that it
     sent at that nonce, because any of them may still use the nonce.

     A reservation that already holds sixteen such calls hands the nonce to no further checkpoint,
     so the post fails under `checkpoint_post_failed` until the nonce is used. Look at the relayer's
     transactions for it. Only a send that the endpoint may have broadcast counts toward the sixteen.
   - **A revert with `InvalidPqSignature`.** The checkpoint store rejected the checkpoint's ML-DSA
     half. A post whose gas limit is too low for the ML-DSA check, about 1.6 million gas of it,
     reverts with the same error. The trading server's own posts take their estimate and a quarter
     more. Otherwise, check these in order:
     - If `checkpointSignerPq()` is not the attested key's id, the vault holds another key. Install
       the pair as [Install a signer's ML-DSA key](reference.md#install-a-signers-ml-dsa-key)
       describes.
     - If `$PQ_KEY_STORE`'s `blobs` names no blob for that id, deploy and check it as steps 2 and 3
       of [Install a signer's ML-DSA key](reference.md#install-a-signers-ml-dsa-key) describe. No
       `setSigner` is needed, and none should run, since it would start a new epoch.
     - Otherwise, check the rejected checkpoint off chain. It is the one whose parent sequence
       number and root are the vault's `latestSeq()` and `latestRoot()`.
       - The public archive holds completed segments only. Replay a copy of the trading server's
         log that holds the segment it is still writing, from its host, as
         [Where things live on the host](reference.md#where-things-live-on-the-host) describes.
       - Replay with `--custody-config <copy of the node config> --signer $SIGNER --pq-key pq-key`.
         That checks each checkpoint's pair against the vault's epochs with the Rust verifier. The
         copy's `[checkpoints] rpc_url` is a read-only endpoint with its key written in, as
         [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it)
         describes.
       - The replay may print
         `newest checkpoint: seq <that seq>, signer epoch <the current epoch>: both halves verify`.
         The vault's verifier then rejects a valid signature. Follow
         [Repoint the vault's ML-DSA verifier](reference.md#repoint-the-vaults-ml-dsa-verifier).
       - The replay may instead fail, naming the ML-DSA half at that sequence number. The enclave
         then signed it wrongly, which no repoint fixes. Tell the owner at once.

**How to tell it is resolved.** The alert resolves when a post succeeds.

## The log check before withdrawals

Use this procedure when an account's payouts endpoint names a `check` for a waiting approval, or
when `log_check_pending`, `log_check_unattributable`, `log_check_unavailable` or
`log_check_awaiting_installation` fires.

The check applies while the current daily turn's rotation set names two or more members.
While it applies, the trading server signs an authorisation only for an approval at or below the
head of the log that the last check verified.

The trading server that holds the turn asks for a check at a boundary through which it keeps its
turn. Within the turn, it asks whenever a checkpoint that it writes covers an approval waiting past
the verified head. An approval therefore waits for the check of its own checkpoint, which usually
lands before the vault holds that checkpoint.

That wait is the rule, not a stall. Turning rotation off leaves the drawn turns in place, and the
check with them, until the timelock's installation of an operator ends the turns. The holder of the
last drawn turn keeps asking for checks. A trading server that does not hold that turn asks for
none, so an approval that it holds waits for the installation. Its payouts endpoint then shows
`waits` as `installation`, and `log_check_awaiting_installation` pages while any approval waits so.

1. Find which check each of an account's waiting approvals depends on:

   ```shell
   curl -sf $API/v1/accounts/<address>/payouts | jq .
   ```

   `<address>` is the account's address. For each approval that is still waiting, the answer's
   `check` says what will cover it:

   - **`waits` as `check`.** This trading server holds the turn and asks for the check.
     `checkpoint_seq` names the checkpoint whose check is due and covers the approval. It is `null`
     while that checkpoint is not written yet, or while an earlier checkpoint's check is asked for
     first.
   - **`waits` as `boundary`.** Nobody has taken the current turn yet, or this trading server does
     not hold it. The answer names the turn, and the `boundary_ms` of the check that will cover the
     approval.
   - **`waits` as `installation`.** Rotation is off, no turn after the last drawn one is assigned,
     and this trading server does not hold it. The approval therefore waits for the timelock's
     installation of an operator.

2. Find how the check runs, and act on it:

   - **Waiting for the installation,** no check that this trading server asks for will cover the
     approval, and `log_check_awaiting_installation` fires while one waits.

     If a promotion into the last drawn turn waits for finality, the approvals wait for the check
     that this trading server asks for once it takes the turn. Otherwise, carry on with the
     governance fallback in [When no standby qualifies](standby.md#when-no-standby-qualifies). The
     approvals are signed once the installation ends the turns.
   - **At a handover,** the successor's trading server is the check. It verified the log through the
     checkpoint it was handed before it started. Nothing needs to be done.
   - **While the operator holds its turn,** the operator's trading server asks the members of the
     turn's order, first to last, to verify a checkpoint.
     - **At a boundary through which it keeps its turn,** the checkpoint is the one that it wrote
       after its `TurnTaken`.
     - **Within the turn,** the checkpoint is the latest one written once a checkpoint covers the
       earliest approval waiting past the verified head. The trading server keeps asking about that
       checkpoint until a member verifies it. Approvals after it then wait for the next check.
     - **The questions and answers.** The operator's enclave signs each question, and each answer is
       an attested verification. The operator's trading server skips its own candidate, and each
       member with no handover endpoint. It also skips each member that sequenced part of the range
       since the last verified head under any release, or that runs a release that did.
     - **`log_check_pending`** fires when no member has verified the checkpoint for 30 minutes.
       Check that the members' trading servers follow the operator, and that their registered
       handover endpoints are reachable from the operator's trading server.
     - **A member that lags.** A member answers only once its replica has verified that checkpoint,
       so a member that lags answers once it catches up.
   - **After a restart,** the trading server restores the verified head that it sealed with its
     keys, if its log holds that checkpoint. Otherwise, it asks for the check again.
   - **After a start from a snapshot past the verified head,** the trading server cannot tell who
     sequenced the range, so it asks no member, and `log_check_unattributable` fires. Restart the
     trading server without `[snapshots]`, so that it replays the whole log.

     **Changes the live system.** The owner must approve the restart.

   - **With no verified head at all,** the next check covers the range from the latest `TurnTaken`
     to the checkpoint that it checks. It therefore needs a member other than the one that held that
     turn. The trading server has no verified head, for example, when the host has kept back the
     sealed one.
   - **When `log_check_unavailable` fires,** this trading server runs without
     `operator.rotation_enabled` or without `[tee.sealing]` while the check applies, so it can
     neither take a turn nor ask for a check. Restart it with both set, as
     [Daily turns](operator-candidate.md#daily-turns) describes for rotation-set members.

     **Changes the live system.** The owner must approve the restart.

**How to tell it is resolved.** `log_check_pending` resolves once a member verifies the checkpoint,
and the waiting approvals are then signed. `log_check_unattributable` resolves once the check can be
asked for or is no longer due. `log_check_unavailable` resolves once the check no longer applies,
for example once an installation ends the turns.

## The trading server has stopped

Use this procedure when `checkpoint_conflict` or `vault_exit_started` fires. Both are Critical, and
in both cases the trading server stops itself.

- **`checkpoint_conflict`.** The vault holds a root or a signing key that the log does not hold.
  There are two possible causes. A second copy of the trading server may be running from a copy of
  the disk, in which case every copy but one stops with this alert. Or the log or the vault's view
  has been altered.

  1. Find the other copy before you do anything else. The host must show which virtual machines are
     running.

     **Do not restart the stopped trading server until the other copy has been found and stopped.**

  2. If there is no other copy, treat it as an integrity incident, as
     [The books look wrong](incident-response.md#the-books-look-wrong) describes.

- **`vault_exit_started`.** The vault's exit against the latest settled checkpoint has begun. No
  checkpoint can follow it, so signed withdrawals, checkpoints and distribution claims have ended
  for good. Accounts recover their funds with proofs, as
  [Checkpoints cannot resume](incident-response.md#checkpoints-cannot-resume) describes.

## How a withdrawal moves

1. The account asks for a withdrawal with `POST /v1/withdrawals`, for at least 10 USDC. The engine
   approves withdrawals in order, up to the cash available, and queues each approval. The queue is
   public at `GET /v1/withdrawals`.
2. Every approval forces a checkpoint. The trading server signs a checkpoint that covers the
   approval, and posts it to the vault through the relayer. It posts one checkpoint at a time. A new
   checkpoint waits until the previous one is final at the `finalized` block, so the pace of
   checkpoints follows the chain's finality. An approval made while a checkpoint is on its way waits
   for that checkpoint, and then for its own.
3. When the covering checkpoint is final and collateral reconciles, the trading server signs an
   authorisation that is valid for 24 hours, and streams it to the account. Anyone may submit the
   authorisation to the vault, which pays the account.

   While the log check applies, the trading server also waits until a check has verified the log
   through the approval. That usually happens while the covering checkpoint is on its way, as
   [The log check before withdrawals](#the-log-check-before-withdrawals) describes.
4. The vault pays an authorisation once the challenge window of the checkpoint it proves against has
   passed. The window is 60 minutes at launch, counted from the checkpoint's posting. Before then,
   the vault rejects the authorisation with `ChallengeWindowOpen`.

   While that checkpoint is younger than a day, the payment counts against a cap shared with
   distribution claims. The cap is a tenth of the vault's USDC per rolling 24 hours at launch, and
   each payment counts for 24 to 25 hours.

   Past the cap, the vault rejects the payment with `YoungCheckpointCapReached` until the checkpoint
   is a day old. The account's payouts endpoint gives both times, `payable_from` and
   `uncapped_from`.
5. An authorisation that expires unclaimed is not signed again automatically. Its account asks for a
   new one with `POST /v1/accounts/{address}/withdrawals/{nonce}/reissue`, which the account signs.

   A withdrawal that waited out the cap has only the minutes between its checkpoint becoming a day
   old and its authorisation's expiry. The reissued authorisation is proven against the same
   checkpoint, and pays with no cap. That also holds after the trading server restarts or a daily
   turn hands over, because the server rebuilds the proof from the authorisation that it logged.

   If a logged proof does not verify, the server proves the approval again at the checkpoint that it
   holds when it restarts. It raises the Warning `payout_proof_unusable` and marks the payout
   `reproved: true`. A reissue then waits for that checkpoint's challenge window. If the cap is
   reached, it also waits until the checkpoint is a day old. Restore the damaged log segment from
   the archive.

   An authorisation's `expires_at` can fall before its `uncapped_from`, as when block time runs
   ahead of the server's. That authorisation is signed again once it expires, and then pays.

### How long a withdrawal takes

On Arbitrum One, a block reaches the `finalized` tag about one Ethereum finality period, around 15
minutes, after its batch is posted to Ethereum. A simulation that assumed Ethereum's 13-minute
finality and `checkpoint_every = 1000` found that an approval is authorised 13 to 27 minutes after
it is made.

The wait has not been measured on Arbitrum One, where the time until a block's batch is posted comes
on top. Measure the wait on the launch deployment, and replace these figures with the measurement.

The challenge window adds 60 minutes to that wait, counted from the checkpoint's posting. A
withdrawal past the cap on payments against young checkpoints waits until its checkpoint is a day
old.

To see whether the cap binds now, read the USDC that payments against young checkpoints may still
take:

```shell
cast call $(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC) 'youngCapRoom()(uint256)' --rpc-url $RPC
```

A withdrawal that is still within that wait is not a stall. Tell the account how long the wait is,
and check again afterwards.

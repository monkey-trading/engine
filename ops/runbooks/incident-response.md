<!-- prose-check -->
# Incident response

Use this runbook for an alert you do not recognise, for an alert that its own runbook does not
resolve, and for anything that looks like an attack. In the first minutes, you have three aims:

- find which class of problem it is;
- keep the books and the funds safe, with the least drastic step that works;
- keep the evidence.

This runbook has these sections:

- [Contacts](#contacts)
- [First five minutes](#first-five-minutes)
- [The ladder of containment](#the-ladder-of-containment)
- [Tell users](#tell-users)
- [Keep the evidence](#keep-the-evidence)
- [By class](#by-class):
  - [The books look wrong](#the-books-look-wrong)
  - [Funds may be at risk](#funds-may-be-at-risk)
  - [Prices look wrong](#prices-look-wrong)
  - [The host misbehaves](#the-host-misbehaves)
  - [Checkpoints cannot resume](#checkpoints-cannot-resume)
  - [A checkpoint was struck](#a-checkpoint-was-struck)
  - [Pages stop arriving](#pages-stop-arriving)
- [After the incident](#after-the-incident)

Find each alert in [Alerts](alerts.md) first. The steps use the shell variables that
[Variables](reference.md#variables) sets up. Commands and their output call a running trading server
a node.

## Contacts

Fill in this table before launch, and keep a copy outside the systems it describes. Nothing in the
trading server decides who is called.

| Role | Name and number | Approves or does |
| --- | --- | --- |
| Deployment owner (OWNER) | | Approves changes to the trading server, its configuration and its administrative instructions, and every step marked as changing the live system. |
| Multisig signers (OWNER) | | Approve timelock proposals, and the guardian's pause and signing key retirement. |
| Operator on call (OWNER) | | Runs the commands in these runbooks. |
| Host and network provider (OWNER) | | Controls the data disk, the virtual machine, port 443 and the metrics network. |
| DNS and registrar account holder (OWNER) | | Controls the API domain's records. |

The trading server posts Critical alerts to the `[alerts.critical]` webhook, and Warnings to the
optional `[alerts.warning]` webhook. The Prometheus rules in `ops/prometheus/engine-node-rules.yml`
page through a different receiver when the trading server goes silent, and when its pages cannot be
delivered.

## First five minutes

Use this procedure when a page arrives that its own runbook does not cover, or when something looks
like an attack.

1. Check whether the trading server answers:

   ```shell
   curl -sf --max-time 10 $API/v1/health
   curl -s --max-time 10 http://<metrics host>:9464/metrics | grep -E '^engine_(withdrawals_paused|last_checkpoint_timestamp_seconds|alert_pages_pending) '
   ```

   `<metrics host>` is the address of the trading server's metrics listener. The first command
   prints `ok`. If it prints nothing, follow [Restart and recovery](restart-and-recovery.md).

2. List the open alerts from the pages you received, and from the console log if you have it. Find
   each alert in [Alerts](alerts.md), and take the first step of its runbook. A Critical page with
   no runbook for its situation is an incident, so continue here.

3. Decide how serious it is, by asking these questions:

   - Can an account, or the house, the account that takes the other side of every trade, lose money
     that it should not? Wrong prices, a wrong book, or an
     administrative instruction that nobody sent are signs of this.
   - Is an account unable to get its money out? Paused withdrawals and stopped checkpoints are signs
     of this.
   - Is a key or a secret exposed? If so, follow [Key recovery](key-recovery.md).
   - Do the public log or the vault disagree with what the trading server reports?
     `checkpoint_conflict`, `collateral_mismatch`, `log_tail_lost` and a failed replay are signs of
     this.

4. Call the owner if the answer to any of the last three questions is yes, and before any step that
   is marked as changing the live system. Have the exact command ready, and the notice that clients
   will see if the step affects them, as [Tell users](#tell-users) describes.

5. Keep the evidence before you restart or change anything, as
   [Keep the evidence](#keep-the-evidence) describes.

## The ladder of containment

Take the least drastic step that stops the harm. Every step except the first, observing, changes the
live system and needs the owner's approval for that action. The guardian's steps also need the
multisig.

| Step | Effect | Reversible | How |
| --- | --- | --- | --- |
| Observe | Nothing changes. | Not applicable | The checks in [First five minutes](#first-five-minutes). |
| Make one market, or every market, reduce-only | Orders that would open or increase a position are rejected. Orders that reduce or close a position are still executed. | Yes, at once | [Make markets reduce-only](reduce-only.md) |
| Post a status notice | One short message is shown to every client. Nothing else changes. | Yes, at once | `$ENGINE admin … set-notice "<text>"` and `clear-notice`, with the owner's approval, as [Tell users](#tell-users) describes. |
| Raise the stress floor | Spreads widen. The floor is at most level 1, and it lapses 72 hours after it is set, unless it is set again. | Yes | `$ENGINE admin … set-stress-floor <level> --market <id>`, with the owner's approval. Without `--market`, the floor applies to every market. |
| The guardian calls `pauseWithdrawals()` | No withdrawal and no distribution claim is paid for seven days. Trading, checkpoints and deposits continue. | The timelock lifts it with `setPauses`, and it also ends after seven days. | `cast send $VAULT 'pauseWithdrawals()' --rpc-url $RPC --account <guardian>` |
| The timelock calls `setPauses(depositsPaused, withdrawalsPaused)` | Deposits, withdrawals or both are paused until the timelock lifts the pause. | Yes, through the timelock | [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock), with a delay of three days. |
| The guardian calls `retireSigner()` | Until the timelock installs a signing key, the vault accepts no checkpoint, and no withdrawal signed in the current epoch. | Only when the timelock installs a new signing key | [New keys](key-recovery.md#new-keys) |
| Stop the trading server by powering off its virtual machine | Everything stops, including trading, checkpoints and the API. The vault's deadlines begin to run. | Restart it | [Restart and recovery](restart-and-recovery.md) |

A guardian step takes effect immediately, and it is the quickest lever on chain. A timelock step
takes at least three days. The guardian cannot extend its own pause. Use the guardian's pause when
funds are leaving wrongly, or may be, and not for a price feed outage.

## Tell users

Use this procedure whenever a containment step affects clients, such as a withdrawal pause or
markets made reduce-only. Tell clients at once, in neutral wording, on the announcement channel and
in the console. The console shows the operator's status notice, which you post as follows.

1. Write the notice. The text is 1 to 280 characters of plain text, with no markup, link or line
   break, and no space at its start or end. The command rejects anything else before it signs.

   - State what clients need to know, and nothing about the cause. Say what is paused or restricted,
     and what is unaffected. Say when the next update will come, if you know.
   - Do not name an attacker, a suspected cause or an amount.

2. Post the notice together with the containment step, not after it.

   **Changes the live system.** The owner must approve this administrative instruction.

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN set-notice "Security maintenance: withdrawals are paused."
   ```

   The command reads the operator's key as in [Variables](reference.md#variables). A new text
   replaces the current notice. The last line of the output is `[{"type":"admin_applied"}]`.

3. Confirm that the trading server serves the notice:

   ```shell
   curl -sf $API/v1/notice | jq .
   ```

   The answer shows the notice's `text` and the time at which it was set, `set_at_ms`.

4. Replace the notice whenever the situation changes, by posting a new text as in step 2.

5. Remove the notice as soon as the containment step is lifted.

   **Changes the live system.** The owner must approve this administrative instruction.

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN clear-notice
   ```

   The engine will not clear a notice when none is set, which is harmless. Afterwards,
   `curl -sf $API/v1/notice` prints `{"notice":null}`.

The notice is an administrative instruction that the trading server sequences. Every trading server
therefore serves it signed, at `/v1/notice` and on the signed stream when the client asks for
`notice=1`. A handover or a restart carries the notice with the log, and the public log shows who
set it and when. The notice moves no value, so the operator in office may set it while votes govern.

**The notice needs a trading server that is sequencing. Sequencing can be frozen or halted, for
example by `log_rollback`, a trusted-time halt or a held log sync. While sequencing is frozen or
halted, the trading server rejects the command. While the trading server is down, the command cannot
reach it. The announcement channel is then the only way to tell clients.**

## Keep the evidence

Use this procedure before you restart or change anything, whenever the books, a key or a certificate
may be involved. Note the time at which you take each step.

1. Save the pages you received, with their timestamps, and the console log, which is the virtual
   machine's serial output, as files.

2. Download the public log and replay it, as
   [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it)
   describes. Keep both the download and the output of `replay`.

3. Save the trading server's identity:

   ```shell
   curl -sf $API/v1/attestation > attestation-$(date -u +%Y%m%dT%H%M%SZ).json
   ```

4. Save the state of the vault and the registry. Run every command in
   [Read the vault and the registry](reference.md#read-the-vault-and-the-registry), and keep the
   output together with the block number at which you read it:

   ```shell
   cast block-number --rpc-url $RPC
   ```

5. Save the metrics:

   ```shell
   curl -s http://<metrics host>:9464/metrics > metrics-$(date -u +%Y%m%dT%H%M%SZ).txt
   ```

**Do not delete, truncate or repair anything on the data disk. Do not restart a trading server that
has stopped itself with `checkpoint_conflict`, `log_recovery_failed` or `log_tail_lost` until the
owner has seen the evidence.**

## By class

### The books look wrong

Use this procedure when a replay of the public log fails, when a root does not match the vault's, or
when `log_tail_lost`, `checkpoint_conflict` or `checkpoint_accounting_overflow` fires. Use it also
when an account's balance does not follow from its events.

The log is the record. Replay checks every instruction and checkpoint in it against the rules and
the signing key.

1. Replay the downloaded log against the enclave's signing address and its ML-DSA key, saved from
   the enclave's verified `/v1/attestation` as `pq-key`:

   ```shell
   $ENGINE replay --log archive --signer $SIGNER --pq-key pq-key
   ```

   The replay prints a line that begins `verified:`, and one that reads
   `PQ-covered through seq <n>; <m> commands after it`. **Any other result is an integrity
   incident.** A `pq` seal is the enclave's ML-DSA signature over every command up to and
   including the command whose sequence number it names. A few commands after the last seal are
   expected. They are the commands of the log's newest second.

2. If the replay fails, make every market reduce-only, as [Make markets reduce-only](reduce-only.md)
   describes.

3. Keep the evidence, and call the owner.

Two of these alerts need more:

- **`log_tail_lost`.** Recovery found that the log ends before instructions that signed log heads
  cover, so instructions that clients saw acknowledged are missing from this disk. **Do not start
  another trading server from this disk.** Look for a copy that reaches further, such as a standby's
  copy or a mirror's.
- **`checkpoint_conflict`.** Two copies of the trading server running from one disk cause this
  alert, and every copy but one stops. Find and stop the extra copy. The host must show which
  virtual machines are running.

### Funds may be at risk

Use this procedure when withdrawal authorisations look wrong, when the vault's balance is below the
ledger and `collateral_mismatch` fires, or when an enclave key is exposed.

1. Have the guardian pause withdrawals. The pause takes effect immediately.

   **Changes the live system.** The owner and the multisig must approve this call.

   ```shell
   cast send $VAULT 'pauseWithdrawals()' --rpc-url $RPC --account <guardian>
   ```

2. Make the markets reduce-only, as [Make markets reduce-only](reduce-only.md) describes.

3. For a collateral mismatch, follow
   [Collateral does not reconcile](withdrawal-stalls.md#collateral-does-not-reconcile). For an
   exposed key, follow [Key recovery](key-recovery.md).

A pause does not reduce any account's balance. It delays withdrawals and exits. Weigh that delay
against the harm that the pause prevents.

### Prices look wrong

Use this procedure when a market's price is far from the venues' prices, when a page says that the
venues disagree, or when executions look wrong.

1. If a crypto venue is down or quiet, BTC-USD, ETH-USD and SOL-USD can lose their price. That case
   has its own procedure in
   [A crypto venue is down or quiet](feed-and-custody-failures.md#a-crypto-venue-is-down-or-quiet).

2. Make the market reduce-only, as [Make markets reduce-only](reduce-only.md) describes.

3. If the price itself is wrong and executions continue, raise the market's stress floor, and
   consider the guardian's pause. [Price feeds](feed-and-custody-failures.md#price-feeds) covers the
   feeds.

   **Do not widen `max_divergence_bps`, or change a market's price rules, during an incident.** They
   are protocol parameters, and changing them is the owner's decision, with a notice period that the
   engine enforces.

   Price rules, tighter or looser, apply only seven days after a listing notice, given with
   `announce-listing --price-rules-from`, or after a vote. That holds whether or not the market is
   reduce-only. Looser rules never go beyond the market's launch rules.

   A notice can be used only within seven days of its time. Rules that would leave a market with
   open positions without a price are rejected, whether or not the market is reduce-only.

A market's spread bands and margin bands change only seven days after a listing notice given with
`announce-listing`, and only within the market's launch bands. During an incident, you therefore
widen spreads with the stress floor and stop new risk with reduce-only, never by listing the market
again.

While votes govern, as [Parameter votes](operator-candidate.md#parameter-votes) describes, the
engine also rejects the operator's listing notices. The members' fast-path vote, which applies at
once, is then the way to raise a margin or a close-out level. It is also the way to set a stress
floor above level 1, or to make a market reduce-only. The operator keeps its own level-1 stress
floor and its own reduce-only switch.

The same rules apply to a market's weekend margin, which a notice given with
`announce-listing --weekend-margin-bps` sets. The production settings give no market a weekend
margin.

A market's calendar has a limit of its own. A new listing of a listed market may not close it within
seven days at any time that its calendar has it open. That holds whatever its weekend margin, and
whether or not it holds positions. For a market with a weekend margin, the new listing also may not
shorten or remove a weekend closure that starts within seven days.

A new listing that only adds hours, or that closes the market from seven days on, is not held back
by this. Hours once added can be taken back only from seven days on, so check such a listing before
you send it.

An unplanned closure at a venue, including an early close, therefore stays off the calendar. The
market has no price while its venues stop quoting, and making it reduce-only stops new risk.

**Close-outs when a market reopens after a closure are the rule working, not an incident.** Margins
do not rise ahead of a weekend or holiday closure, and no account is closed out because a market
closes. A market can reopen at a different price, which takes some accounts below their close-out
level. Those accounts are closed out on the first prices after the reopening, and the house bears
any loss beyond their balances.

A burst of close-outs when a market reopens after a weekend is
therefore expected. It is most likely in WTI, silver, Japan 225 and US Tech 100, whose weekend moves
are the largest against their margin.

### The host misbehaves

Use this procedure in any of these cases:

- `clock_drift`, `trusted_time_unavailable` or `unattested_certificate` fires;
- feeds go missing;
- the log is shorter than the vault, and the start fails with `checkpoint_startup_failed`;
- a second copy of the trading server appears.

The host controls the clock, the disk, the network, and when the virtual machine runs. It cannot
read or forge the enclave's keys or the signed log. It can delay, drop, replay and stop things. A
disk that was rolled back, a second copy of the trading server, and a forwarded port that answers
the certificate authority are all signs of a misbehaving host.

1. Do not trust what the host says about the trading server. Trust the attestation, the signed
   answers, which `engine verify-response` checks, and the replay.
2. For `clock_drift` and `trusted_time_unavailable`, check the host's UDP path to the Roughtime
   servers, from which the trading server takes its time; the host's own clock plays no part. Both
   alerts halt sequencing by themselves, and sequencing resumes once the time checks out again.
   [Trusted time](feed-and-custody-failures.md#trusted-time) has the details.

### Checkpoints cannot resume

Use this procedure when the trading server is down and cannot be restored. Use it also when the key
is lost beyond the timelock's reach, or when the operator cannot be replaced in time. Use it also
when `vault_exit_started` fires.

The vault's own safety net is the exit against the latest settled checkpoint. The owner must
decide to let it run, because the exit is permanent. It ends signed withdrawals, checkpoints and
distribution claims for good.

1. Work out the deadline. Anyone may start the exit `exitPeriod()`, 14 days at launch, after the
   posting of the latest checkpoint whose challenge window has passed, whether or not a challenge
   holds it. The checkpoint store's `exitDueAt(exitPeriod)` gives that deadline in seconds since
   the Unix epoch:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   PERIOD=$(cast call $VAULT 'exitPeriod()(uint64)' --rpc-url $RPC | cut -d' ' -f1)
   cast call $STORE 'exitDueAt(uint64)(uint256)' "$PERIOD" --rpc-url $RPC
   ```

   The exit then takes the latest settled checkpoint, which `latestPastWindow()` gives. A settled
   checkpoint is past its window, and no challenge holds it or any checkpoint before it.

   **A checkpoint holds the exit off only once its challenge window has passed.** A checkpoint
   can be posted less than the window, 60 minutes at launch, before the deadline. It then leaves the
   exit open until its window ends, and an exit started then takes the checkpoint before it.

   A governance recovery, such as new keys or a new operator, needs the
   timelock's three-day delay after the replacement is ready, as [Key recovery](key-recovery.md) and
   [Running as a standby](standby.md) describe. The owner decides whether a recovery can finish
   first.

2. Meanwhile, keep the public log available. The mirrors and the archive's bucket must between them
   serve every completed segment, because clients need the log to build their proofs. With
   `archive.local_window`, the hosts and mirrors redirect older segments to the bucket.

3. Once the exit is open, anyone can start it, and anyone can register claims during the claim
   window, `claimWindow()`. A running trading server raises `vault_exit_started`, and on chain the
   normal calls revert with `ExitActive`. After the window, accounts are paid pro rata from what the
   vault holds, and the house's remainder goes out through the timelock. The vault values each
   account's equity at the root's marks.

4. Build the vault calls from the log alone, for an account, for the house, or for a vault deposit
   id, at the exit's checkpoint. Once the exit has started, that checkpoint is the vault's
   `exitSeq()`. Before that, it is the checkpoint that `latestPastWindow()` gives, which the
   bundle's first call, `startExit`, freezes as the exit's:

   ```shell
   if [ "$(cast call $VAULT 'exitStartedAt()(uint64)' --rpc-url $RPC | cut -d' ' -f1)" = 0 ]; then
     SEQ=$(cast call $STORE 'latestPastWindow()(bool,uint64,bytes32,uint64)' --rpc-url $RPC | sed -n 2p | cut -d' ' -f1)
   else
     SEQ=$(cast call $VAULT 'exitSeq()(uint64)' --rpc-url $RPC | cut -d' ' -f1)
   fi
   $ENGINE exit-proof --log archive --seq $SEQ --account <address> > exit-$SEQ.json
   $ENGINE exit-proof --log archive --seq $SEQ --house > exit-house-$SEQ.json
   $ENGINE exit-proof --log archive --seq $SEQ --deposit <id> > exit-deposit-$SEQ.json
   jq -r '.calls[] | .what, .calldata' exit-$SEQ.json
   ```

   `<address>` is the account's address, and `<id>` is a vault deposit id. The last command lists
   each call's description and its encoded data. `exit-proof` fails unless the log's instructions
   reproduce the checkpoint's root, and the vault checks every proof against the root it accepted. A
   running server's `GET /v1/accounts/{address}/exit` proves at the same checkpoint while it holds
   that checkpoint's tree. It answers 404 once it does not, as after a restart that began past it.

   An account's principal that is not yet final joins its claim through the `registerExitCredits`
   calls that follow its `registerExit`. It does so only where the vault's own deposit records match
   the credits that the root holds for the account.

   A deposit made after a reorganisation of the chain, at an id where the root holds another
   receipt, is refunded to its payer through the `refundReceipt` call that `--deposit <id>` builds.
   Send that call while claims are being registered.

5. Send each call in the order listed. Skip a call whose description says that the vault rejects it.

   **Changes the live system.** The owner must approve each call that you send.

   ```shell
   cast send $VAULT <calldata> --rpc-url $RPC --account <sender>
   ```

   `<calldata>` is one call's data from step 4, and `<sender>` is the Foundry keystore account that
   sends it. Someone other than the account may send the call, and the payment still goes to the
   account.

6. Tell the people affected, plainly, what the owner decided, and when.

### A checkpoint was struck

Use this procedure when `checkpoint_struck` fires. Use it also when a client reports that the
trading server answers every request with status 503 and the message "the vault struck this node's
checkpoints and retired its signer".

The alert means that someone proved to the vault that two artefacts signed under one signer epoch
cannot both be true. The artefacts are checkpoints, log heads or command seals. They name different
roots, prefixes or seal links at one sequence number. The strike is the vault's own act, and no
guardian call is needed to make it.

A proof submitted to the vault's input proof contract, `InputProof`, strikes an epoch in the same
way. Such a proof shows that a checkpoint's counts of the chain events that the trading server
mirrors are wrong. The counts may differ from a contract's own records, or fall below an earlier
checkpoint's counts. They may also leave out an event emitted more than the allowed lag before the
checkpoint.

The vault invalidated that epoch's checkpoints whose challenge window had not passed, together with
every checkpoint after them. It moved its latest checkpoint back to the last one left.

The vault also retired the current signing key in either of two cases:

- the struck epoch's key is the vault's current signing key;
- the strike invalidated at least one checkpoint.

When it retired the signing key, the vault marked the current epoch as struck. It paused
withdrawals, distribution claims and MONKEY mints. A strike that falls in neither case retires
nothing and pauses nothing.

1. **Confirm it on chain.** Read the strike from the vault and its checkpoint store:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'epochStruck(uint64)(bool)' <epoch> --rpc-url $RPC
   cast call $STORE 'strikePaused()(bool)' --rpc-url $RPC
   cast call $VAULT 'struckEpoch()(uint64)' --rpc-url $RPC
   cast call $VAULT 'signerEpoch()(uint64)' --rpc-url $RPC
   cast call $VAULT 'checkpointSigner()(address)' --rpc-url $RPC
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   ```

   `<epoch>` is the alert's `epoch` field. The first command prints `true`.

   When the strike retired the signing key, `strikePaused()` prints `true`. `struckEpoch()` then
   prints the epoch whose signing key the strike retired.

   With rotation on, the strike normally promoted the next member in the same transaction.
   `checkpointSigner()` then prints the new member's standby key, and `signerEpoch()` is one more
   than `struckEpoch()`. `checkpointSigner()` prints the zero address only while no promotion has
   landed, as step 4 describes. `latestSeq()` prints the last checkpoint that the strike left, from
   which the log resumes.

2. **Keep the evidence.** Save the strike's transaction, which the alert's message names. A page
   raised from the vault's record alone names no transaction. Find the strike in the store's events
   instead:

   ```shell
   cast logs --address $STORE 'CheckpointsStruck(uint64 indexed,address indexed,address,uint64,uint64,bool,uint64,address)' --from-block <a block before the strike> --rpc-url $RPC
   ```

   Save both artefacts that the transaction carries. Save the trading server's log and its published
   log as they stand. Follow [Keep the evidence](#keep-the-evidence).

   Work out which artefact is false. A forged checkpoint or head means that the key or the enclave
   may be compromised. Follow [Key recovery](key-recovery.md) for the key.

   A strike through the input proof carries no second artefact. Save the proof's event instead. The
   event names the signer epoch, the checkpoint's sequence number, the kind of proof and the source
   whose events the proof counted:

   ```shell
   cast logs --address $INPUT_PROOF 'InputsProven(uint64 indexed,uint64 indexed,address indexed,uint8,uint8,address,address,uint256)' --from-block <a block before the strike> --rpc-url $RPC
   ```

   The kind is the first unindexed value, and the source is the second:

   - Kind 0 means that the source's own records contradict the checkpoint's counts. Kind 1 means
     that the counts fall below an earlier checkpoint's. Kind 2 means that the checkpoint leaves out
     an event older than the allowed lag.
   - Sources 0 to 5 are, in order, the vault, the staking contract, the registry, the schedule, the
     parameter vote and the fault proof.

   Call the owner with both values.

3. **Expect the trading server to be frozen.** When the strike retired this trading server's signing
   key, the trading server rejects every client request with status 503. The exceptions are the
   operator's admin route and the standby vouch.

   The trading server still answers reads and the stream. It keeps stamping prices, but it posts no
   checkpoint. It does not lift the rejection in this process. A restart does not help, because
   the next signing key's enclave resumes trading.

4. **Recover under the next signing key, with rotation on.** The strike has already asked the
   schedule to promote the next member, in the same transaction. Check that the promotion landed:

   ```shell
   cast call $VAULT 'checkpointSigner()(address)' --rpc-url $RPC
   cast call $VAULT 'signerEpoch()(uint64)' --rpc-url $RPC
   ```

   The signing key is a new address, and the epoch is higher than the struck epoch. If it is not,
   anyone may call `promote()`. Call it, and read the revert:

   ```shell
   cast send $SCHEDULE 'promote()' --rpc-url $RPC --account <caller>
   ```

   A promotion passes over these members:

   - the member that holds the struck key;
   - every member that held an assignment of the current turn;
   - every member whose standby key has no root vouch and was vouched for only under struck epochs,
     directly or through other standby keys.

   When every member's standby key rests only on the struck epoch, with no root vouch, no member is
   promotable. The call then reverts with `NoQualifiedPosition`, and you follow step 5. The root
   vouches that the timelock gives the members' keys prevent this in the first epoch, as
   [Register your standby key](operator-candidate.md#register-your-standby-key) step 3 describes.

   When a member is promoted, it starts in process from its copy of the log. A strike retired a
   signing key, so the member cuts the copy back to the checkpoint that the promotion recorded, the
   vault's latest checkpoint left. When the strike left the vault no checkpoint, the member cuts the
   copy back to the end of the log's genesis instead, as step 6 describes.

   The member drops every instruction after that point, and every custody cursor past it. Its first
   instruction records `ResumeAfterRollback`. Every market reopens through its pre-open window, and
   `GET /v1/notice` names the rollback.

   Members whose standby key rests only on struck epochs, with no root vouch, raise
   `standby_key_excluded`. Restart each of them. The restart seals a new standby key. The member
   then asks for a vouch, and writes a new registration for its candidate to send. Have the timelock
   root-vouch each new key, as
   [Register your standby key](operator-candidate.md#register-your-standby-key) step 3 describes.

5. **Recover through the timelock, with rotation off or no promotable member.** The timelock
   installs the next enclave. Follow [New keys](key-recovery.md#new-keys), and skip its first step,
   because the vault has retired the signing key already.

   The timelock's `setSigner` takes the timelock's delay, three days at launch. The new enclave
   starts with `run --new-key`. It cuts its copy to the vault's finalized latest checkpoint, as a
   takeover does, and resumes in the same way.

   Withdrawals stay paused for that delay, so start it at once. Weigh it against
   [Checkpoints cannot resume](#checkpoints-cannot-resume).

6. **Recover when the strike left no checkpoint.** A strike can leave the vault no checkpoint. This
   happens when no checkpoint that the vault held was settled, as in the first hour after launch.
   Check whether the vault holds one:

   ```shell
   cast call $VAULT 'hasCheckpoint()(bool)' --rpc-url $RPC
   ```

   The command prints `false` when the strike left none. With rotation on, the promoted member then
   goes on from the end of the log's genesis. The member checks every instruction up to that point
   against its configuration, except the operator that the genesis recorded. It checks that
   operator's chain and vault only, because its configuration names its own admin key.

   The end of the genesis is a `pq` seal right after the genesis's house capital credit. The
   trading server writes that seal as soon as its genesis ends. A copy that holds no such seal fails
   the promoted start with `promotion_start_refused`. So does a copy with an instruction before the
   seal that the trading server's start does not sequence.

   The promoted member credits every deposit and staking event again from the vault and the staking
   contract.

   The cut also drops what the operator recorded after the genesis. A log without a carried genesis
   records its emission schedule with `init-emissions` after the genesis. A log whose genesis has no
   `[genesis.staking]` records its staking configuration with `init-staking` after the genesis. A
   carried genesis holds both, as the launch log's does, and the cut keeps them.

   Send each dropped instruction again, as steps 8 and 9 of
   [First deployment](deploy-and-rollback.md#first-deployment) describe, with the same values. The
   engine accepts `init-emissions` only when the emission schedule's start time is at or after the
   instruction's own timestamp. It accepts `init-staking` only when the staking start time is at or
   after the instruction's own timestamp.

   The trading server timestamps each instruction when it processes it, so a resent instruction
   carries the current time.

   When the engine rejects `init-emissions` because its start time has passed, the log's MONKEY
   emissions stop. They resume only under a new minter, as
   [Deploy and rollback](deploy-and-rollback.md) describes. When the engine rejects `init-staking`
   because its start time has passed, staking cannot start on this log.

   With rotation off, or with no promotable member, the next enclave's start rejects the struck log
   with `takeover_without_checkpoint`. Recovery then takes a new log under a new release. A new log
   cannot run the genesis again once its start times have passed. The carried genesis rejects a
   `[genesis.staking]` start in the past. The staking setup rejects a start earlier than the log's
   latest timestamp.

   Build a release whose genesis names new start times. Have the timelock approve it and install the
   next enclave. Then start that enclave on an empty log directory. The start drops the custody
   cursors that the old log left, and the trading server credits every deposit again from the vault.

   A carried genesis keeps the emission schedule that it carries, so MONKEY emissions go on. A log
   with no carried genesis cannot record its emission schedule again. The minter's start is fixed,
   and the engine rejects a start behind the sequenced time. That log's MONKEY emissions therefore
   stop until a new minter is deployed, as [Deploy and rollback](deploy-and-rollback.md) describes
   for a new minter.

   This recovery takes the timelock's delay, three days at launch. Meanwhile, withdrawals stay
   paused and the exit period runs. Weigh it against
   [Checkpoints cannot resume](#checkpoints-cannot-resume).

   In either recovery, tell users that the trades made before the strike are lost. No payment was
   made against them, because no checkpoint was settled.

7. **Wait for payments to resume by themselves.** Withdrawals, distribution claims and MONKEY mints
   stay paused until a checkpoint of a later signer epoch is settled. A settled checkpoint is past
   its challenge window, 60 minutes at launch, and no challenge holds it or an earlier checkpoint.
   Nothing else lifts the pause.

   The trading server reissues the unpaid withdrawal authorisations under the new epoch, and a nonce
   that was paid before the strike stays paid. A strike never moves the vault back past a checkpoint
   that a payment has proved against. Payments prove only against settled checkpoints.

   ```shell
   cast call $STORE 'strikePaused()(bool)' --rpc-url $RPC
   ```

   The command prints `false` once payments have resumed.

8. **Keep the guardian as the backstop.** The strike retires the signing key by itself, so the
   guardian need not call `retireSigner()` for the struck key. The guardian's pause and retirement
   stay available for a failure that no artefact proves, as
   [The ladder of containment](#the-ladder-of-containment) describes.

9. **Appeal the held half within 7 days, when the member was honest.** A strike that slashed a
   member's self-bond holds half of it in the contract that struck, unless that was the
   availability contract. A data vendor's bad quote or a bug in a release can strike an honest
   member. The member may then appeal the held half to MONKEY stakers, from its candidate account.

   Once 7 days pass with no appeal, anyone can burn the held half. An appealed hold follows the vote
   instead.

   Find the hold that the strike made, and read it:

   ```shell
   cast logs --address <dispute contract> 'BondHeld(uint256 indexed,address indexed,uint64 indexed,uint256)' \
     --from-block <a block before the strike> --rpc-url $RPC
   cast call <dispute contract> 'holdOf(uint256)((address,uint64,bool,uint64,uint192))' <hold> --rpc-url $RPC
   ```

   - `<dispute contract>` is the contract that struck.
   - `<a block before the strike>` is any block before the strike's transaction.
   - `<hold>` is the hold's id. In the output of `cast logs` it is the second topic, since the first
     topic is the event's signature.

   **Changes the live system.** The owner must approve the appeal, which posts the current price
   bond in USDC. **The member loses the bond unless stakers uphold the appeal with quorum.** A
   rejected appeal pays the bond to the voters that rejected it. An appeal without quorum pays it to
   the vault as house capital, or to the vault's governance once the vault's exit has started.

   `$BOND_APPEAL` is the appeal contract, as [Appeals](watcher.md#appeals) finds it. Approve the
   bond, then appeal:

   ```shell
   ESCROW=$(cast call $BOND_APPEAL 'escrow()(address)' --rpc-url $RPC)
   BOND=$(cast call $ESCROW 'bondOf(uint8)(uint256)' 1 --rpc-url $RPC | cut -d' ' -f1)
   cast send $USDC 'approve(address,uint256)' $BOND_APPEAL "$BOND" --account <candidate> --rpc-url $RPC
   cast send $BOND_APPEAL 'appeal(address,uint256,uint8,uint256)' <dispute contract> <hold> <grounds> "$BOND" \
     --account <candidate> --rpc-url $RPC
   ```

   - `<candidate>` is the Foundry keystore that holds the member's candidate account.
   - `<grounds>` is `1` for a vendor's error or `2` for a release's bug.

   The appeal reverts in these cases:

   - `AppealTooSoon`, in the hold's own second;
   - `AppealClosed`, once 7 days have passed;
   - `VaultNotFollowed`, after a move to a new vault, once the operator registry follows the new
     vault.

   Once the appeal is accepted, stakers vote, as [Appeals](watcher.md#appeals) describes. Once the
   vote has ended and the appeal is resolved as upheld, read the appeal's id and claim the bond back.
   Anyone may send the claim, and the bond always goes to the member:

   ```shell
   APPEAL=$(cast call $BOND_APPEAL 'appealOf(address,uint256)(uint256)' <dispute contract> <hold> \
     --rpc-url $RPC | cut -d' ' -f1)
   cast send $BOND_APPEAL 'claimBond(uint256)' "$APPEAL" --account <candidate> --rpc-url $RPC
   ```

**How to tell it is resolved.** The resolution shows in four ways:

- `strikePaused()` prints `false`;
- `checkpointSigner()` names the new signing key;
- the new trading server posts checkpoints;
- `checkpoint_struck` no longer raises a page.

Tell users, as [Tell users](#tell-users) describes, that markets reopened from an earlier point of
the log. Tell them too what the rollback notice says.

### Pages stop arriving

Use this procedure when one of these Prometheus rules fires:

- `EngineNodeDown`: no metrics scrape has succeeded for a minute.
- `EngineAlertPagesFailing`: pages failed or were dropped in the last 15 minutes.
- `EngineAlertDeliveryFailing`: three posts failed in 5 minutes.
- `EngineAlertLinesDropped` or `EngineAlertOutboxOverflow`: the trading server dropped or rejected
  pages.
- `EngineAlertRouteOff`: no delivered bundle holds a webhook's URL. Deliver it, as
  [Secrets](key-recovery.md#secrets) describes.

The trading server posts its pages through a durable outbox. It retries each page with a backoff for
up to an hour per run, bounded by `alerts.outbox.max_age`. A page is removed once the receiver
accepts it, once the receiver rejects it permanently, or once its retry budget runs out. A permanent
rejection is a redirect, or a 4xx status other than 408 and 429. The Prometheus receiver is separate
on purpose, so that a dead webhook is not silent.

1. Check the receiver first. The webhook's URL is a credential, so a rotated URL fails every post.
2. Check the trading server's outbound network.
3. Read what is queued:

   ```shell
   curl -s http://<metrics host>:9464/metrics | grep '^engine_alert_pages_pending'
   ```

**How to tell it is resolved.** Pages queued while the receiver was down are delivered once it
returns, oldest first, and `engine_alert_pages_pending` falls back to 0.

## After the incident

1. Write down what happened, in order, with the times, the commands you ran, the approvals for them,
   and the evidence you kept.
2. State the cause as far as it is known, and state what is not known.
3. For every alert that had no runbook for its situation, and every step in these runbooks that was
   wrong or missing, change the runbook within the same week.

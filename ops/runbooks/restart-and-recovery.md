<!-- prose-check -->
# Restart and recovery

Use this runbook to restart the trading server, to find out why it will not start, and to recover
from a lost or damaged data disk. The trading server's state is its log. Every instruction is
written to the disk before a client is told that it applied, so a stopped or crashed trading server
loses no acknowledged instruction. A restart replays the log, checks it against the vault, opens the
sealed keys, and carries on.

The steps use the shell variables that [Variables](reference.md#variables) sets up. Commands and
their output call a running trading server a node.

This runbook has these sections:

- [Facts that shape every step](#facts-that-shape-every-step)
- [Restart a healthy trading server](#restart-a-healthy-trading-server)
- [The trading server will not start](#the-trading-server-will-not-start)
  - [A log shorter than the vault](#a-log-shorter-than-the-vault)
  - [A log the posted head does not hold](#a-log-the-posted-head-does-not-hold)
  - [A log tail the enclave did not write](#a-log-tail-the-enclave-did-not-write)
  - [Rebuild the derived stores](#rebuild-the-derived-stores)
  - [Daily snapshots](#daily-snapshots)
- [A lost or damaged data disk](#a-lost-or-damaged-data-disk)
- [After any restart](#after-any-restart)

## Facts that shape every step

- **Every stop of the image is a hard stop.** The guest ignores an ACPI shutdown request, so the
  engine neither drains its queue nor writes a final checkpoint. Instructions after the last
  checkpoint stay in the log, and the next checkpoint that the restarted trading server signs covers
  them. A trading server run by hand, outside the image, drains and writes a final checkpoint on
  SIGTERM or Ctrl-C.
- **The log lines go to the serial console.** Capture the guest's serial console to a file on the
  host, and keep it. Every `alert =` line that this runbook mentions is read there, and the webhook
  receives the same alerts as pages.
- **A restart replays the log past the newest recovery cache.** The production template takes a
  cache every five minutes of sequenced time.
  - A start reads the newest cache, and checks the posted log head over the instructions since the
    head. It replays at most about five minutes of instructions, and sequences again. The API
    answers nothing meanwhile.
  - On a book of 100,000 accounts, a debug build on a shared development machine did this in about
    20 seconds, from a cache five minutes of launch flow old.
  - The account history index resumes from the history that the cache holds. That history trails
    the cache's checkpoint when the index was behind the log as the cache was taken.
  - The start then also reads the instructions between the history and the cache's checkpoint, and
    the index takes those instructions again after the start. History pages therefore wait until the
    index reaches the log's end.
  - Outside those instructions, the start reads only the log's newest segments, back to its last
    checkpoint. A restart therefore takes no longer on an old log than on a new one.
- **Without `[snapshots]`, a restart replays the log past the newest daily snapshot.** A first
  release and every rotation member run without `[snapshots]`.
  - Such a release starts from the newest daily snapshot in `[daily_snapshots]` that the vault has
    finalized, and whose checkpoint its log holds. It replays only the instructions after it, at
    most about a day of them.
  - A `pq` seal is a log entry in which the enclave signs, with ML-DSA-65, every command up to and
    including the command whose sequence number it names. The replay checks the instructions' seals
    on a pool of threads, one per core unless `node.replay_workers` sets another number. It
    therefore runs faster on more cores.
  - The same machine, with six threads checking seals, replayed about 6,300 instructions a second. A
    day of launch flow therefore takes about 26 minutes. Loading and checking the snapshot adds
    about 40 CPU-seconds at 100,000 accounts.
  - These figures are projected from the whole replay's rate, not measured at launch scale. The
    start's time does not grow with the log's age.
  - The chart history and the dashboard figures continue from what the snapshot carries, so they
    answer as before the restart.
  - The start still reads the log from the posted log head when the head is older than the
    snapshot's last 65,536 instructions. That is a few posting intervals at most.
  - A new account history index (below) may run on a log whose oldest segments have left the host.
    It then takes the log from the daily snapshot before the start of its retention, which
    `archive.local_window` keeps on the host.
  - After `history.retention` grew, the start first puts back from the archive's bucket the segments
    that the longer retention holds. It puts back the whole log when the host holds no daily
    snapshot from before that retention.
- **Some starts replay much more.** Plan a restart's downtime from these cases.
  - A start may find no usable daily snapshot, with `snapshot_start_refused` or none written yet, as
    in a log's first day. It then replays every instruction in the log. 30 days of launch flow,
    about 246 million instructions, take about 11 hours.
  - Such a start first puts back every segment that `archive.local_window` removed, read from the
    archive's bucket. The log's volume therefore needs room for the whole log while it runs.
  - With `[snapshots]`, a start that finds no usable cache (`snapshot_rejected`) replays the whole
    log. It also rebuilds the history index from the log, which takes longer still.
  - A cache's replay state is what a replay holds at the cache's checkpoint besides the engine's
    state. With `[daily_snapshots]` too, the start rejects a cache that carries no replay state, so
    that its daily snapshots go on. Such a cache is one from an earlier release, or one taken while
    the stats worker was stopped.
- **A restart keeps the keys.** With `[tee.sealing]`, the same image and configuration on the same
  chip open the same sealed keys. The enclave address, the signer epoch, the TLS key and therefore
  `$PIN`, the certificate, and the outstanding withdrawal authorisations are unchanged. A restart
  needs no governance action.
- **A restart can wait on the chain.** If a posted checkpoint has not yet become `finalized`, the
  start waits for it before it opens the log, for up to `custody.evm.finality_stalled_after`, which
  is 30 minutes in the template. After a restart that follows a recent post, expect the API to take
  up to that long to answer.
- **Time must be trusted first.** Nothing is sequenced until the first Roughtime sample arrives,
  which sets the trading server's clock. Each later sample is compared with that clock, and
  sequencing halts if a sample is beyond the drift limit of it. See `clock_drift` in [Alerts](alerts.md).
- **Deadlines run while the trading server is down,** as
  [Deadlines that run while the trading server is down](reference.md#deadlines-that-run-while-the-trading-server-is-down)
  describes. Note the time of the last checkpoint before you begin.

## Restart a healthy trading server

Use this procedure when a working trading server must restart: to pick up a rotated secret, or when
an alert's entry in [Alerts](alerts.md) sends you here. Clients cannot trade from the stop until the
trading server sequences again.

1. Note the time and the sequence number of the last checkpoint:

   ```shell
   cast call $VAULT 'lastCheckpointAt()(uint64)' --rpc-url $RPC
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   ```

2. If new risk during the restart is a concern, make the markets reduce-only first, as
   [Make markets reduce-only](reduce-only.md) describes.

3. Stop the VM, and start it again with the same data disk and no marker files: no `new-key` and no
   `predecessor`.

   **Changes the live system.** The owner must approve this restart.

4. Watch the console. A healthy start logs these lines, in this order:

   - the enclave, the configuration and the TLS key, attested;
   - the history index, opened;
   - `recovered from log`, with the counts of instructions and checkpoints;
   - the Roughtime servers;
   - `metrics up`;
   - `api up over TLS`;
   - `first trusted time sample: sequencing started`.

5. Check the trading server:

   ```shell
   curl -sf $API/v1/health
   curl -sf $API/v1/attestation | jq -r .enclave_address
   curl -sf $API/v1/attestation | jq -r '.tls_public_key_sha256[2:]'
   ```

   The first command prints `ok`. The second prints `$SIGNER`, and the third prints `$PIN`, so the
   pin is unchanged. Then confirm the following:

   - `cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC` rises again within a few minutes.
   - The metric `engine_withdrawals_paused` returns to `0` after the first reconciliation. It reads
     `1` until then.
   - No page is open that was not open before the restart, and the pages from the stop, such as
     `EngineNodeDown`, resolve.

6. Restart the companion processes that depend on the trading server, which is the benchmark
   worker, as [Companion processes](deploy-and-rollback.md#companion-processes) describes.

   A trading server with `[benchmarks]` may find a daily rollover unpaid when it starts, or reach
   its next rollover before the worker's first snapshot. It then sequences only required
   instructions until the worker has delivered a snapshot, and `benchmark_sync_pending` fires
   meanwhile.

   The exception is when the registry has installed an operator in place of the log's key, which
   `benchmark_sync_skipped` reports, as [Running as a standby](standby.md) describes.

7. Tell clients that any signed request to reissue a withdrawal that was queued before the restart
   was lost. The account sends the same signed body again, which stays valid until a new
   authorisation replaces it.

**How to tell it is resolved.** The checks in step 5 pass, and `latestSeq()` rises.

**When to escalate.** If the trading server will not start, follow
[The trading server will not start](#the-trading-server-will-not-start).

## The trading server will not start

Use this procedure when a start fails. The console prints `refusing to serve: <cause>` under one of
the alerts in the table below, and the image then powers the VM off. Clients cannot trade until the
trading server starts.

**Do not delete log files, the checkpoint sidecar or the sealed keys to make a rejection go away.**
Each rejection is a check that has found something wrong, and the log is the only record of the
books.

1. Read the cause after the colon in the console's `refusing to serve:` line, and the alert it
   appears under.

2. Find the alert in this table, and take the first action:

   | Alert | What it checks | First action |
   | --- | --- | --- |
   | `secret_missing`, `secrets_unreadable` | These are not rejections. The trading server lacks a delivered secret, or its sealed secrets file does not open. For a chain or screening key, it holds and serves only its delivery listener. | Deliver the secrets, as [Secrets](key-recovery.md#secrets) describes. The start then continues. |
   | `secrets_start_failed` | The first read of the chain failed on a delivered key. The VM powers off after five minutes, or once a new bundle is sealed. | See `secrets_start_failed` in [Alerts](alerts.md). |
   | `clocksource_unprotected` | Whether the guest kernel times on the TSC that Secure TSC protects, at the frequency the hardware reports. The cause may name the clock that the kernel uses instead. The host then made the kernel mark the TSC unstable at boot, for example by naming another hypervisor in its CPUID leaves. Or the cause may name a frequency below 1000 MHz. The host then asked at launch for a frequency that the hardware cannot count in, and the kernel calibrated the TSC against clocks that the host emulates. | For another clock, the kernel's earlier console line `Marking TSC unstable due to <reason>` says why. Start the VM as [Boot on an SEV-SNP host](../../image/README.md#boot-on-an-sev-snp-host) describes, with no other hypervisor's CPUID leaves. For a low frequency, the host's launch request is wrong, so launch again asking for the processor's TSC frequency. Never run the trading server on another clock. |
   | `enclave_key_failed` | Whether the sealed keys can be opened or made. They cannot be opened or made when none are sealed for this release and generation, or when the configuration changed. Nor can they when the chip is another one, or the firmware is lower. A `new-key` marker beside an existing file also stops them. | Follow [Key recovery](key-recovery.md). |
   | `signer_unregistered` | This is not a rejection. The vault does not name this key, so the trading server serves only its attestation. | Governance registers the key, as [New keys](key-recovery.md#new-keys) describes. |
   | `custody_connect_failed` | Whether the custody adapter can start. It cannot when the providers are unreachable, or too few agree on the chain and the token. | Follow [Feed and custody failures](feed-and-custody-failures.md). |
   | `checkpoint_startup_failed` | The log against the vault, before anything is written. The cause is one of these: `vault signer differs from this enclave; signer recovery is required`; `log is shorter than the latest posted checkpoint`; `log differs from the latest posted checkpoint at seq N`; `vault did not authenticate the posted checkpoint`; a checkpoint RPC that cannot be read; a checkpoint sidecar naming work that the log does not hold. | The first action depends on the cause, as the list below the table gives. |
   | `log_rollback` | With `[log_heads]`, the log against the newest head that this enclave key posted on chain. That head is the current signer epoch's, or, while that epoch holds none, the newest head of the earlier epochs that the key signed. The info line `startup checks the log against the head signer epoch <epoch> posted`, before the alert, names the epoch. The rejection means that the log ends before the posted sequence number, or that the log's cumulative command-prefix digest differs at that number. The disk was rolled back, the host cut the log, or a second copy of the key sequenced a fork. | Follow [A log the posted head does not hold](#a-log-the-posted-head-does-not-hold). |
   | `log_heads_startup_failed` | With `[log_heads]`, whether the posted head can be read through the custody quorum within the finality budget, and whether the poster can be built. After a change of `log_heads.relayer` or `log_heads.contract`, the cause can also be a log-head submission deployment mismatch. The stored reservation carries no authority. | For a read that fails, follow [Custody RPC providers](feed-and-custody-failures.md#custody-rpc-providers). For a deployment mismatch, move `/data/log/log-head-submission.json` aside, and start again. |
   | `log_tail_unauthenticated` | The log's newest entries against the journal MACs this enclave writes at the end of every batch. The start stops before anything is written in two cases. One is entries past the last such MAC that an anchor outside the log names. The other is a log with none of this enclave's MACs. After the replay, a read of the log that ended where nothing the enclave holds authenticates it stops the start too. A promoted member's anchors also include the checkpoint and the head that its promotion fixed, and the end of the copy that its sealed keys name. Its restart also stops on a copy that ends short of that end, or that fails its checks against the outgoing operator's identity that its sealed keys name. It stops too on a copy that does not end on that operator's seal, or on a rebuilt link right after its last instruction, signed on both halves by a key that the restart holds to an identity. | Follow [A log tail the enclave did not write](#a-log-tail-the-enclave-did-not-write). |
   | `log_recovery_failed` | The log against the configuration and the rules. It rejects a configuration that names another operator, client authentication, access policy, chain, vault, genesis or sub-account factory than the log records. It also rejects one that names no sub-account factory where the log records one. It also rejects a signature or root that does not verify, and an instruction after the last checkpoint that the enclave key did not seal. | Compare the configuration with the log's banner, as step 3 describes. A configuration that differs from what the log records is the wrong configuration, so use the one the log was written under. Never edit the log. |
   | `history_recovery_failed`, `marks_cache_failed` | Whether the account history index and the marks cache can be opened or repaired. Both are derived from the log. | Follow [Rebuild the derived stores](#rebuild-the-derived-stores). |
   | `staking_terms_mismatch` | Whether the configured staking contract is the registry's `staking()`. It also checks that the staking configuration has that contract's `epoch()` and `cooldown()`, both where the log records it and where the configuration's genesis would record it. | If the staking contract or the genesis differs, fix the configuration and make a new release. If the log differs, it cannot be repaired on a live log, so stop and call the owner. |
   | `governance_record_mismatch` | Whether the schedule's governance record, read through the custody providers, names the vote and fault proof contracts the configuration names, once it names any. The message names both addresses. | The configuration names the wrong contract. Replace it through a new release that names the recorded ones. |
   | `sub_account_factory_mismatch` | With `[custody.sub_accounts]`, the trading server reads the factory and its implementation through the custody providers at a final block. It checks that they run the code whose keccak-256 the configuration pins. It checks that the factory has the configured init-code hash for clones of its implementation. It also checks that the factory derives the engine's address for a probe owner and index. The message names both values, and for a code hash the contract's address. | The configuration names the wrong factory or hash. Replace it through a new release that names the deployed factory. A code hash that differs from `contracts/test/fixtures/sub_account_code.json` means that the deployed factory was built from other source or settings, so deploy the factory again from the release's commit. |
   | `emission_schedule_mismatch` | Whether the emission schedule that the log records has the minter's period budget, from which its MONKEY cap was derived, and the minter's start. | Stop and call the owner. It cannot be repaired on a live log. |
   | `rollback_resumption_failed` | Whether the rollback kept beside the log since a cut to a checkpoint, or a promotion's cut to its predecessor's last seal (`rollback.json`), is recorded as the start's first instruction. The engine rejected the record, or the log could not be written. | Restart once. If the start fails the same way again, stop and call the owner. Do not remove `rollback.json`. Without it, the start resumes with no market in a pre-open window. |
   | `rollback_record_unreadable` | Whether the rollback record kept beside the log, `rollback.json`, reads and parses. A record that the host damaged or truncated fails here, and so does one that the disk could not read. | Restart once. If the start fails the same way again, stop and call the owner. **Do not remove or edit `rollback.json`.** Without the file, the start resumes with no market in a pre-open window. An order that a client cancelled in the instructions that the cut dropped is then working again, and it fills on the first price. |
   | `genesis_refused`, `protocol_activation_failed` | Whether the configuration's genesis, or the newest protocol version, applies to this log. | The configuration is wrong for this log, or the build is older than the log. Use the release that wrote the log, as [Know before you start](deploy-and-rollback.md#know-before-you-start) describes. |
   | `benchmark_sync_prerequisites_missing` | Whether a log with a rollover schedule records the client authentication, the operator and the toxicity weighting. | A production log always records them, so call the owner. |
   | `collateral_relay_failed` | Whether the vendor collateral relay can be set up. With SEV-SNP, the usual cause is a missing `tee.processor`. | Fix the configuration, which needs a new release. |
   | `legacy_withdrawal_unproven` | Whether each inherited withdrawal has a canonical finality proof. | This is not expected on a production log, so call the owner. |

   For `checkpoint_startup_failed`, take the first action for its cause:

   - **A log behind or different from the vault.** Follow
     [A log shorter than the vault](#a-log-shorter-than-the-vault).
   - **An unreadable RPC.** Follow [Feed and custody failures](feed-and-custody-failures.md).
   - **`cannot read the staking contract's epoch and cooldown`,** with a staking configuration in
     the log or the genesis. The custody providers' quorum is lost, as
     [Feed and custody failures](feed-and-custody-failures.md) describes.
   - **`reading the minter`, `reading the minter's emissions start` or `reading MONKEY's cap`.** The
     read of `custody.evm.minter` through the custody providers failed, so check the configured
     address first. An address with no code at the final block that the read names fails with
     `the minter's address holds no minter`.

     A contract that is not the minter reverts `monkey()`. The quorum is then lost while each
     provider's `custody_rpc_provider_failed` warning says `execution reverted`. Either means that
     the configuration is wrong. Otherwise the custody providers have failed, as for the staking
     contract.
   - **`reading the sub-account factory`,** with `[custody.sub_accounts]`. The read of the
     configured factory failed, so check the configured address first. An address with no code
     fails with `decoding the factory's implementation`.

     A contract that is not the factory reverts every call. The quorum is then lost while each
     provider's `custody_rpc_provider_failed` warning says `execution reverted`. Either means that
     the configuration is wrong, so act as for `sub_account_factory_mismatch` in the table.
     Otherwise the custody providers have failed, as for the staking contract.
   - **A failed check of the input proof,** with `[checkpoints] input_proof`. At each start, the
     trading server reads the configured input proof and checks it against the vault. Each of these
     causes means that the configuration is wrong:

     - `InputProof <address> has no code` names an address that holds no contract.
     - `InputProof <address> serves vault <vault>, not custody.vault <vault>` names an input proof
       over another vault.
     - `custody.vault <vault> does not name InputProof <address> among its dispute contracts`
       names an input proof that the vault was not deployed with.

     A contract that is not the input proof reverts the trading server's reads of it. The quorum is
     then lost while each provider's `custody_rpc_provider_failed` warning says
     `execution reverted`. That also means that the configuration is wrong.

     Replace a wrong configuration through a new release that names the input proof that the vault
     was deployed with. Otherwise the custody providers have failed, as for the staking contract.

3. To compare the configuration with what the log records, replay a downloaded archive, as
   [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it)
   describes:

   ```shell
   $ENGINE replay --log archive
   ```

   The replay prints the log's banner:

   ```text
   verified: <n> commands, <n> checkpoints, final root 0x…, protocol V…, client auth …, operator 0x… (chain …, vault 0x…)
   checkpoint signers: 0x…
   ```

   The operator, chain and vault must equal the address of the configuration's
   `operator.public_key`, `custody.chain_id` and `custody.vault`.

**When to escalate.** Call the owner for every rejection that the table says cannot be repaired on a
live log, and before you replace a log.

### A log shorter than the vault

Use this procedure when `checkpoint_startup_failed` names
`log is shorter than the latest posted checkpoint` or
`log differs from the latest posted checkpoint`. The log on this disk ends before a checkpoint that
the vault has already accepted, or its bytes differ from it.

The disk was rolled back or replaced, or the host altered it. The trading server will not start,
because signing on this log would diverge from the vault.

1. Do not start the trading server again, and keep the disk as it is.

2. Find a copy of the log that reaches the vault's `latestSeq`. Look first at a standby's copy, as
   [Running as a standby](standby.md) describes, and then at the archive mirrors. A mirror holds
   completed segments only, so the tail after its last segment is not in it.

3. Check the candidate copy, where `<candidate>` is its directory:

   ```shell
   $ENGINE replay --log <candidate>
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   cast call $VAULT 'latestRoot()(bytes32)' --rpc-url $RPC
   ```

   The replay prints a line that begins `verified:`. Its last checkpoint's sequence number is at
   least the vault's `latestSeq`, with the same root as `latestRoot`.

   A rotation member's copy lacks the segments that its `archive.local_window` removed. Add
   `--archive-config <the member's config>`, which first puts them back into the copy from the
   archive's bucket, as
   [Keep a window of the log on the host](log-archive.md#keep-a-window-of-the-log-on-the-host)
   describes.

4. Put the copy on a fresh data disk with the configuration, and start the trading server as
   [Restart a healthy trading server](#restart-a-healthy-trading-server) describes.

   **Changes the live system.** The owner must approve replacing the log.

**When to escalate.** If no copy reaches the vault's checkpoint, the books after the last mirrored
checkpoint cannot be rebuilt. Stop, and call the owner. This is the case that the exit exists for,
as [Checkpoints cannot resume](incident-response.md#checkpoints-cannot-resume) describes.

### A log the posted head does not hold

Use this procedure when `log_rollback` fires at start, naming a range of sequence numbers that the
log does not hold, or one sequence number whose link differs. The LogHeads contract holds a head
signed by this enclave key that this disk's log does not reproduce. The disk was rolled back or the
host cut the log, or a second copy of the key sequenced a fork. The trading server will not start,
and writes nothing.

A standby's takeover drops the outgoing key's tail by design, and does not raise this alert. Posted
heads are kept for each signer epoch, and the new epoch starts with none.

1. Do not start the trading server again, and keep the disk as it is.

2. Read the head that the start checked. The console line
   `startup checks the log against the head signer epoch <epoch> posted` names its epoch:

   ```shell
   cast call $LOG_HEADS 'heads(uint64)(uint64,bytes32,uint64,uint64,uint64)' <epoch> --rpc-url $RPC
   ```

   The first two values are the head's sequence number and link. Without that console line, start
   from the vault's current epoch:

   ```shell
   cast call $VAULT 'signerEpoch()(uint64)' --rpc-url $RPC
   cast call $VAULT 'signerAtEpoch(uint64)(address)' <epoch> --rpc-url $RPC
   ```

   While `heads` answers sequence number 0 and `signerAtEpoch` is the enclave's address, try the
   epoch before. The alert named the missing sequence numbers, or the sequence number whose link
   differs.

3. **If the rejection is at the same sequence number with a different link, this is a fork, not a
   disk problem.** The key sequenced on another copy. Stop, and call the owner.

   A start from a recovery cache also stops in the same way when the instructions after the head,
   through the cache, do not give the cache's digest. That is a fork, or those instructions are
   damaged on the disk.

   To tell them apart, run `engine replay --every-seal` on a copy of the log. A damaged instruction
   fails its seal check there. Plain `engine replay` checks in full only the first and last seal of
   each run, so it passes damage confined to the seals between. Damaged instructions are a disk
   problem. Follow step 4 for a copy that holds them.

4. Otherwise, find a copy that holds the missing range. Look first at a standby's copy, as
   [Running as a standby](standby.md) describes, and then at the archive mirrors. A mirror holds
   completed segments only, so a tail inside the active segment is not in it.

5. Check the candidate copy, where `<candidate>` is its directory:

   ```shell
   $ENGINE replay --log <candidate>
   ```

   The replay prints a line that begins `verified:`, and its last sequence number is at least the
   posted one. The start compares the posted link itself, so it rejects a wrong copy before it
   writes anything. A rotation member's copy needs `--archive-config`, as in step 3 above.

6. Put the copy on a fresh data disk with the configuration, and start the trading server as
   [Restart a healthy trading server](#restart-a-healthy-trading-server) describes.

   **Changes the live system.** The owner must approve replacing the log.

**When to escalate.** Call the owner for a fork, and when no copy holds the missing range.

### A log tail the enclave did not write

Use this procedure when `log_tail_unauthenticated` fires at start, before or after the log replays.

Every batch that the enclave writes ends with a journal MAC, under a key that only the enclave
holds. A start cuts the complete entries after the last MAC in the log that the enclave's own key
verifies. Those entries are a batch that a crash cut short before its sync, so they were never
acknowledged.

The start does not cut them when an anchor outside the log names a later sequence number. The
entries were then acknowledged, and the host's copy no longer authenticates them. The server
therefore will not start, and changes nothing. The anchors are these:

- the posted log head;
- the vault's checkpoint;
- the final checkpoint that a handover's sealed keys carry;
- on a promoted member, the checkpoint and the head that its promotion fixed;
- on a promoted member, the end of the copy that its sealed keys name, which the log must reach.

The alert's message names the last entry that the enclave verified, the log's last entry and the
anchor's sequence number. Two messages come after the replay:

- `the log changed after its tail was checked` means that the replay's own read of the log ended
  where nothing that the enclave holds authenticates it. Or it ended short of a promoted member's
  sealed end.
- `the host changed the log's lines` means that a journal MAC among the enclave's own writes does
  not verify over the lines before it. The MAC can be anywhere in the log that the replay read. A
  line was put there, removed or changed.

A promoted member's restart also rejects a copy that does not replay under the outgoing operator's
identity that its sealed keys name.

1. Do not start the trading server again, and keep the disk as it is.
2. If the message ends `a log from a release before the journal`, the log holds no journal MAC or
   seal of this enclave's. In that case, check whether this release was started directly on a log
   that an earlier release wrote. That is never supported.

   The log must reach a release with the PQ-covered log through a handover, as
   [Know before you start](deploy-and-rollback.md#know-before-you-start) describes. If this release
   was started directly on such a log, start the earlier release again on the log, then hand over.
3. Otherwise, the host changed the log's tail or its lines, or lost them, after the enclave wrote
   them. Get the log from a member's copy or the archive, as
   [A log the posted head does not hold](#a-log-the-posted-head-does-not-hold) describes for a
   truncated log. Check it with `engine replay` under the enclave's key before you put it back.
4. Call the owner before you start the server on a replaced log.

### Rebuild the derived stores

Use this procedure when `history_recovery_failed`, `marks_cache_failed`, or an alert about the
history index or the marks cache sends you here. The account history index and the marks cache are
derived from the log, and they are rebuilt from it when their directory is gone. Account history
and price history may be unavailable to clients until the rebuild finishes. The books are not
affected.

1. Stop the VM, and mount the data disk on the host.

   **Changes the live system.** The owner must approve the restart.

2. Remove the derived stores, and nothing else.
   - **Without `[snapshots]`,** remove `history/`. A start still goes on from the newest daily
     snapshot, and the chart history before it is lost with `history/` (`marks_cache_rebuilt`).

     To derive the chart history again from the log, also move the `[daily_snapshots]` directory
     aside for this start, which then replays the whole log. Move it back once the server sequences.

   - **With `[snapshots]`,** the account history index is in `snapshots/`. Remove `snapshots/` and
     `history/`. The recovery caches go with them, so this start replays the whole log.

3. Start the VM. The rebuild is a replay, so allow time in proportion to the length of the log. The
   account history index is rebuilt from the log's start, so every segment of the log must be on the
   host. Bring back any segment moved off it first, from the archive.

**How to tell it is resolved.** The console reaches `history index holds the log's tip`.

### Daily snapshots

Use this procedure when `daily_snapshot_failed` or `daily_snapshot_unreadable` fires.

With `[daily_snapshots]` in the configuration, the trading server writes the engine's state at the
first checkpoint that it writes on each UTC day. It writes the state into the directory that the
section names, and serves each file beside the log's archive.

With `[archive]` too, the trading server uploads each snapshot to the bucket as soon as it is
published. It serves a snapshot that the host no longer holds by a redirect to the bucket.

`engine replay --snapshots` starts a range of the log from a day's snapshot, so an audit replays the
log's days in parallel. A snapshot is not part of the books. A replay checks it against the log's
checkpoint, and against the replay state that a replay of the log before it ends with. The replay
accepts nothing that the snapshot alone says.

Every start, and every rotation member's replica, goes on from the newest usable snapshot:

- The enclave signed it on both halves, ECDSA and ML-DSA, under the pair that the vault records for
  its checkpoint.
- The vault has finalized its checkpoint, as
  [Standing as an operator candidate](operator-candidate.md) describes.

Without such a snapshot, the start replays the whole log.

A snapshot that an earlier release wrote with ECDSA alone is not usable. Until a release that signs
snapshots with both halves has written its first snapshot, every start therefore replays the whole
log. That happens by the first checkpoint of the next UTC day.

A missing or damaged snapshot costs an audit or a start time, never correctness, and clients are
not affected. A start with no usable snapshot does, however, need every segment of the log on the
host.

With `[archive]`, the host keeps a snapshot until the bucket holds it, and until its timestamp is
more than `daily_snapshots.local_window` (30 days) before the newest. The host also keeps the newest
of the snapshots past that window. That is at most 32 snapshots, about 13 GB at 100,000 accounts.
The manifest keeps listing every snapshot.

Without `[archive]`, the trading server keeps every day's snapshot. The directory grows by about
420 MB a day at 100,000 accounts. Size the data disk for the months that it must hold, or move old
snapshots off the host, as step 4 describes.

Beside the marks cache in `history/`, the marks task keeps a frozen copy of the cache at some
checkpoints. They are the checkpoints of the three newest listed snapshots, and of the snapshot
being written. A start restores the chart history from those copies. `history/` therefore holds up
to five times the cache's size.

1. Read what the trading server lists:

   ```shell
   curl -sf $API/v1/archive/snapshots/manifest.jsonl | jq -c '{file, seq, ts, bytes}'
   ```

   There is one line for each day on which the trading server sequenced and wrote a checkpoint. A
   day with no line is a day with no snapshot. An empty answer means that no snapshot has been
   written yet. The answer 404 means that the configuration has no `[daily_snapshots]`.

2. For `daily_snapshot_failed`, read the alert's message. It names the cause: the writer did not
   start, the writer was still writing the last snapshot, or the state could not be encoded or
   written.

   The trading server tries again at the next UTC day's first checkpoint, and the alert resolves
   when a snapshot is published. Check the free space and the permissions of the snapshot directory
   on the data disk.

   Two causes, which the message names, publish nothing until the trading server restarts. They are
   a writer that did not start, and a stats worker that stopped or stopped folding the replay state.

   **Changes the live system.** The owner must approve the restart, as
   [Restart a healthy trading server](#restart-a-healthy-trading-server) describes. The alert alone
   is no reason to restart outside a planned window, since no client is affected.

3. For `daily_snapshot_unreadable`, read the alert's message. A request failed, and answered 500.
   The directory's manifest or a listed file could not be read, or the file's length or SHA-256 hash
   differs from its listing. Request the file that the message
   names, and print the listed hash beside it:

   ```shell
   curl -sf $API/v1/archive/snapshots/manifest.jsonl | jq -r 'select(.file == "<file>") | .sha256'
   curl -sf $API/v1/archive/snapshots/<file> | sha256sum
   ```

   `<file>` is the name from the manifest. The first command prints the listed hash. The second
   prints the hash of what the trading server serves, which for a file that fails is the hash of
   an empty answer, `e3b0c442…`. If the manifest itself failed, check the permissions and the disk
   of the snapshot directory instead.

   A file that fails or does not match is damaged. With `[archive]`, the trading server never
   uploads it and keeps it on the host, and the same alert names it with a `snapshot` field. Stop
   the trading server, mount the data disk on the host, remove the file and its line in the
   directory's `manifest.jsonl`, and start the trading server again. A replay in ranges then takes
   that day from the snapshot before it.

   **Changes the live system.** The owner must approve the stop and the start. Remove only the
   damaged file and its line.

4. To keep the directory within the disk with `[archive]`, check that the bucket takes the
   snapshots:

   ```shell
   curl -s http://<metrics listener>/metrics | grep '^engine_archive_snapshot'
   ```

   `engine_archive_snapshots_pending` is at most one or two, and
   `engine_archive_snapshots_removed_total` rises by one a day once the host holds 30 days of
   snapshots. For some minutes after a start, the pending count holds every snapshot on the host
   while the trading server reads each back from the bucket.

   A pending count that stays up comes with `archive_upload_lagging`, which
   [Log archive](log-archive.md#when-archive_upload_lagging-fires) covers.

   - **`daily_snapshot_unremovable`** fires for a snapshot that the host cannot remove. Check the
     permissions and the attributes of the file and of the snapshot directory, which the trading
     server must be able to write.
   - **Do not remove a snapshot by hand.** The host removes each once the bucket holds it.
   - **`daily_snapshot_lost`** fires, naming its file, for a snapshot that left the host before the
     bucket held it. Stop the trading server. Put a copy of the file back into the snapshot
     directory, or remove its line from `manifest.jsonl`, and start the trading server again.

   Without `[archive]`, copy the snapshots off the host first, by downloading each file that the
   manifest lists, as
   [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it) does
   for segments. Then remove old files and their lines from the manifest, in one stop of the trading
   server, with the same approval as step 3. Keep the newest snapshot.

**How to tell it is resolved.** The manifest lists a snapshot for the day after the alert, and
`curl -sf $API/v1/archive/snapshots/<file>` answers 200.

**When to escalate.** Call the owner if `daily_snapshot_failed` fires on two days running after the
disk and the permissions check out.

## A lost or damaged data disk

Use this table when part of the data disk is lost or damaged.

| What is lost | Effect | What to do |
| --- | --- | --- |
| `history/` only | Nothing is lost, and the index rebuilds. | Follow [Rebuild the derived stores](#rebuild-the-derived-stores). |
| `snapshots/` | The recovery caches, and with `[snapshots]` the account history index and the segment catalog. The books are not affected. | Start the trading server. It replays the whole log, rebuilds the index and the catalog, and takes a cache again at its first checkpoint. |
| The `[daily_snapshots]` directory | The daily snapshots and their manifest. The books are not affected. | Start the trading server. The writer starts empty and takes a snapshot at its first checkpoint, and an audit merges the ranges of the lost days. |
| `alerts/` | Pages not yet delivered are lost. | Start the trading server. The outbox is created empty. Check `engine_alert_pages_pending`. |
| The cursors | The deposit and staking scans start again from `custody.evm.start_block`, and credit nothing twice. | Start the trading server. The scan is slow to catch up, and `custody_deposits_lagging` fires meanwhile. |
| The log | The books. | Find a copy that reaches the vault's `latestSeq`, as [A log shorter than the vault](#a-log-shorter-than-the-vault) describes. |
| The sealed keys, or the chip | The signing key. | Follow [New keys](key-recovery.md#new-keys). |
| `config.toml` | The release's configuration. | Take the published configuration of the release that the vault names. That is its `production.toml`, or in staging the member's own file, `staging.toml`, `staging-b.toml` or `staging-c.toml`. Compute the release from the file's `sha256sum` and the release's launch digest, as steps 1 and 2 of [How the enclave key is kept](key-recovery.md#how-the-enclave-key-is-kept) describe. The result must equal the vault's `currentRelease()`, or the keys do not open. A rotation-set member that is not in office runs its own release, so compare its result with the fourth field of the registry's `candidateOf(<candidate>)` instead. |

## After any restart

- Write down what stopped, when it stopped, and how long the checkpoints were stale, from
  `lastCheckpointAt()` before and after. The owner needs this if a deadline came close.
- If the stop was not planned, find its cause in the console log before you close the incident.
  `sequencer_failed`, `task_stopped` or `sequencer_stalled` means a fault in the trading server.
- A `log_rollback` while running means that an on-chain head overtook this log, through a
  truncation or a second copy of the key. **Do not restart onto a cut-down disk**, as
  [A log the posted head does not hold](#a-log-the-posted-head-does-not-hold) describes.
- In either case, read [Incident response](incident-response.md).

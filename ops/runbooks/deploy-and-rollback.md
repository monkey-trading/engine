<!-- prose-check -->
# Deploy and rollback

Use this runbook to prepare a release, to deploy the contracts and the first release, to upgrade to
a new release, and to return to the previous one.

A release is a launch measurement, which identifies the image, together with a configuration file.
The vault's timelock names one release as the only release that may hold the enclave's keys. A first
deployment, a new image and a changed configuration therefore follow the same procedure. Even a
one-line change to the configuration makes a new release, because the configuration's SHA-256 is
part of the release's identity.

The steps use the shell variables that [Variables](reference.md#variables) sets up. Commands and
their output call a running trading server a node. Every step marked **Changes the live system**
needs its own approval, and an approval for one step does not cover the next.

This runbook has these sections:

- [Know before you start](#know-before-you-start)
- [Prepare a release](#prepare-a-release)
- [Deploy the contracts](#deploy-the-contracts)
- [Deploy the rotation contracts](#deploy-the-rotation-contracts)
- [Deploy the bond escrow](#deploy-the-bond-escrow)
- [Deploy the holds and availability challenges](#deploy-the-holds-and-availability-challenges)
- [Deploy the price vote](#deploy-the-price-vote)
- [Deploy the appeal contract](#deploy-the-appeal-contract)
- [Release the alpha vault's held shares](#release-the-alpha-vaults-held-shares)
- [Deploy the replay dispute game](#deploy-the-replay-dispute-game)
- [Name the replay dispute game](#name-the-replay-dispute-game)
- [Move the registry to the first release](#move-the-registry-to-the-first-release)
- [First deployment](#first-deployment)
- [Upgrade to a new release](#upgrade-to-a-new-release)
- [If the handover does not finish](#if-the-handover-does-not-finish)
- [Roll back](#roll-back)
- [Companion processes](#companion-processes)
- [Staging](#staging)

## Know before you start

The first bullets below hold for every upgrade. The bullets that begin "The release that brings
in" each name a change that an earlier release cannot read. Each says how to upgrade across that
change, and how to roll back over it. Read every one that lies between the running release and the
new one.

- **The running release keeps sequencing until its successor has taken the keys.** Trading does
  not stop while governance names the new release. Do not stop the running release to speed things
  up. Once the vault names another release, the running release's own sealed keys no longer open,
  and stopping it loses them, as [Key recovery](key-recovery.md) describes.
- **A new release may not be able to go back.** The trading server activates the newest protocol
  version when it starts. A build older than a protocol version cannot replay a log that has
  activated that version. Compare `ProtocolVersion::LATEST` between the running tag and the new tag
  by running the following command once for each tag:

  ```shell
  git grep -h "const LATEST" <tag> -- crates/core/src/protocol.rs crates/core/src/protocol/
  ```

  If the two values differ, the upgrade cannot be rolled back to the old image, and a problem must
  be fixed with a further release.
- **While operator rotation is on, `setCurrentRelease` reverts with `RotationActive`.** The release
  that the vault names is then the release of the current operator.
  - To name a release, the timelock approves it for the operator's candidacy, and the candidacy
    moves to it, as
    [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator)
    describes.
  - The handover that follows is the one in [Upgrade to a new release](#upgrade-to-a-new-release).
- **While the log check applies, the keys carry the head that the last check verified.** The
  keys also carry each release that handed them on past that head.
  - A release whose build does not carry the log check, or does not record those releases, rejects
    keys that carry them. Its handover stops the running release, and then fails.
  - The check applies only while the current turn's set names two or more members. Turning rotation
    off leaves it in place until an installation ends the turns.
  - Once the check no longer applies, the trading server drops the head and those releases from its
    sealed keys. It rejects a handover until it has done so. Once the turns have ended, an upgrade
    or a rollback to such a build therefore hands over as usual.
  - Until then, upgrade and roll back only between releases that carry the log check and record the
    releases that handed the keys on, as [Daily turns](operator-candidate.md#daily-turns) describes.
- **A running release hands its keys only to an enclave that it can bind to its operator.**
  - From the release that checks standby keys on, the running release accepts a successor's request
    only in one case. The successor's own standby key must sign it, and the operator key must admit
    that key, as step 4 of [Upgrade to a new release](#upgrade-to-a-new-release) describes.
  - A running release from before that check reads neither, and its successor sends it neither. That
    upgrade therefore hands over by the older release's rules.
  - A release from before that check cannot receive the keys from one after it. It neither reads the
    running release's challenge, nor signs its request with a standby key.

  **A rollback to a release from before the check therefore goes through
  [New keys](key-recovery.md#new-keys), never a `predecessor` file.**
- **The release that brings in hybrid TLS goes to the current operator first.**
  - From it, a trading server accepts only the X25519MLKEM768 key exchange from another.
    `engine admin`, the benchmark worker that it runs and `engine ct-watch` accept only that
    exchange from a trading server.
  - A trading server on an earlier release offers none, so one on the new release cannot follow it.
    One on an earlier release still follows one on the new release, whose API serves a client
    without ML-KEM.
  - Never stop the current operator to upgrade. Its keys are sealed per release, and pass only from
    a running predecessor.
  0. With rotation on, have the timelock approve the new release for every candidacy in the rotation
     set in one batch, at least the timelock's delay before step 1. Use one `setReleaseApproval`
     call for each candidacy, with that candidacy's own digest and configuration hash, as
     [Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch)
     describes.

     Add a `recordProgram` call for each candidacy's release to the same batch, as
     [Record the release's guest](#record-the-releases-guest) describes.

     Step 2 gives each member only until the next turn boundary, which is shorter than the delay.

     **Changes the live system.** The owner must approve the batch.
  1. Upgrade the current operator by [Upgrade to a new release](#upgrade-to-a-new-release), or, with
     rotation on, by
     [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator).
     Members and standbys on the earlier release keep following it.
  2. Upgrade every member and standby, with rotation on before the next turn boundary. A member on
     the earlier release that takes the turn could not be followed by those on the new one.

     A member moves its candidacy with `setRelease`, which voids its standby key. Register its new
     one, as [Register your standby key](operator-candidate.md#register-your-standby-key) describes.
     Until that lands, admit its new enclave for its next take, as
     [Admit your enclave for a take](operator-candidate.md#admit-your-enclave-for-a-take) describes.

     Have the timelock root-vouch every member's new key in one batch, as step 3 of that procedure
     describes. Until the batch lands, every new key rests on the current epoch alone, so a strike of
     that epoch would leave no member promotable. Each member's trading server raises
     `standby_keys_single_epoch` meanwhile.
  3. Move to the new `engine admin`, benchmark worker and `engine ct-watch`. Keep the previous
     release's binaries.

  A rollback to a release from before hybrid TLS runs the other way, as [Roll back](#roll-back)
  describes. The previous `engine admin`, benchmark worker and `engine ct-watch` go first, then
  every member and standby, then the current operator.

  A move withdraws the approval of the release that it leaves. With rotation on, the timelock
  therefore first approves every candidacy's earlier release again, in one batch, as in step 0.
- **The release that brings in X-Wing hands over under it from then on.** Its successor takes the
  keys and the delivered secrets from a running release from before it once, over DHKEM(X25519), and
  raises the Warning `handover_classical_kem`.
  - Right after that upgrade, rotate the delivered secrets: the RPC provider keys, the vendor keys
    and the webhook URLs, as [Secrets](key-recovery.md#secrets) describes. They crossed a classical
    KEM.
  - With rotation on, upgrade every member before the next turn boundary, as for hybrid TLS. A
    running release with X-Wing rejects a successor from before it, so a member on an earlier
    release cannot take a turn from one on it.
  - Deliver secrets with the `engine admin` of the enclave's release. A tool with X-Wing rejects an
    enclave from before it, and a tool from before it cannot read an enclave's offer that names
    X-Wing.
  - A rollback to a release from before X-Wing goes through [New keys](key-recovery.md#new-keys),
    never a `predecessor` file.
- **The release that brings in the hybrid identity changes what its attestation and its keys hold.**
  Its attestation is a v2 bundle, which binds the enclave's ML-DSA-65 key, and its keys carry that
  key's seed.
  - An earlier `engine verify-attestation`, `engine ct-watch` or browser verifier rejects a v2
    bundle outright. Before the current operator upgrades, move `engine ct-watch` to the new
    release and ship a console build that carries this release's browser verifier. Both read v2
    alone.
  - One release may bring in both hybrid TLS and the hybrid identity. Neither order of
    `engine ct-watch` and the operator then works. A new watcher cannot reach an earlier server, and
    an earlier watcher rejects the new attestation.

    Upgrade the current operator first, then move `engine ct-watch` immediately after. Expect the
    earlier watcher to raise Critical `attestation_unverified` in that window, and keep the window
    short.
  - No verifier takes a v1 bundle, so pin only manifests of releases with the hybrid identity. A
    server then cannot drop the ML-DSA half by serving an earlier attestation of the same address.
  - A release from before the hybrid identity cannot accept keys that carry an ML-DSA seed. As a
    successor, it cannot read the holder's challenge, which names the keys' format. It sends no
    request, its log reports the unknown `key_set` field, and the holder keeps serving.

    **A rollback to a release from before the hybrid identity therefore goes through
    [New keys](key-recovery.md#new-keys), never a `predecessor` file.** With rotation on, every
    member upgrades before the next turn boundary, as for hybrid TLS.
- **The release that brings in hybrid frames changes the signed stream's frames.** Its frames are
  version 2, with ML-DSA chain points, and its followers require the points.
  - A follower cannot cross this release in either direction. A follower on an earlier release
    rejects every version 2 frame. A follower on this release rejects an earlier release's version 1
    frames, which carry no points.
  - With rotation on, a rotation set therefore cannot upgrade across this release by handover while
    its members follow. Relaunch a deployment that runs an earlier release on this one, with new
    keys from [New keys](key-recovery.md#new-keys). Otherwise, accept that the current operator
    stops commands under Critical `liveness_unconfirmed` until every member has moved. No member's
    copy follows, so none confirms.
  - Before a trading server running with `--standby` runs this release, give its `[standby]` the
    operator's ML-DSA key id in `pq_key_id`, which `engine verify-attestation` prints from the
    operator's verified attestation. Its configuration does not load without it. After a promotion
    or a `setSigner` replacement, set the new operator's id ([Running as a standby](standby.md)).
  - Ship a console build that carries this release's browser verifier before the current operator
    upgrades, since an earlier verifier rejects version 2 frames.
- **The release that brings in hybrid member messages signs every message between trading servers
  with both halves.**
  - Its standby keys hold an ML-DSA-65 key. An admission names the standby key's ML-DSA-65 key.
  - These messages carry both signatures:
    - its handover and secrets requests;
    - the confirmation and acknowledgement;
    - the log check's questions and answers;
    - the members' liveness statuses.
  - For a release that crosses this one alone, upgrade the current operator first, as for hybrid
    TLS.
    1. Approve the release for every candidacy, as step 0 above describes.
    2. Upgrade the current operator by [Upgrade to a new release](#upgrade-to-a-new-release), or,
       with rotation on, by
       [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator).
    3. Upgrade every other member and standby, with rotation on before the next turn boundary.

    An operator on an earlier release reads no attestation of a member on this one, which names an
    ML-DSA-65 key. It vouches for none of its new standby keys. Members that move first therefore
    count for nothing, and that operator stops commands under Critical `liveness_unconfirmed`.

    From the operator's upgrade, the log check finds no member to verify its checkpoints. An
    operator on this release rejects an earlier member's log-check answers, and an earlier member
    rejects its questions.

    With rotation on and a set of two or more, withdrawals past the verified head wait until a
    member on this release answers. `log_check_pending` fires after 30 minutes. Upgrade the members
    promptly after the operator. From the next boundary, an operator on this release also rejects an
    earlier member's handover request.
  - A release that crosses both this one and the PQ-covered log, or hybrid frames, cannot keep a
    rotation set confirming by any order. The PQ-covered log needs the members first, and this
    release needs the operator first. Hybrid frames stop every member's following both ways.

    Relaunch it on new keys from [New keys](key-recovery.md#new-keys), or accept the
    `liveness_unconfirmed` outage until every member has moved.
  - Staging and the launch log start fresh on a release that carries all of them, so this order
    binds only later upgrades.
  - Its successor takes the keys and the delivered secrets from a running release from before it
    once, signing on ECDSA alone, and raises the Warning `handover_classical_signatures`. For that
    upgrade, sign the successor's admission with the running release's `engine admin`, which
    writes the form that the running release reads. Run the new `engine admin` for every admission
    after it.
  - A running release with hybrid member messages rejects every request signed on ECDSA alone, and a
    release from before them cannot read its challenge. **A rollback to a release from before hybrid
    member messages therefore goes through [New keys](key-recovery.md#new-keys), never a
    `predecessor` file.**
  - Every rotation-set member must run this release before rotation turns on.
  - The operator counts a member's liveness statuses on the ECDSA half of its promotable standby key
    until it has verified that key's attestation, under the Warning `standby_key_unattested`. From
    then on, it counts them on both halves.
  - An earlier member's attestation names no ML-DSA-65 key. Until it upgrades, its statuses count on
    its promotable key's ECDSA half alone, under that Warning. They do not count at all while it has
    no promotable key.
- **The release that brings in the operator's hybrid admin key changes nothing on the wire until an
  ML-DSA-65 key is in use.**
  - Its holder asks for an admission's ML-DSA-65 half in two cases. In the first, its configuration
    names `operator.pq_public_key`. In the second, its configuration names an operator registry.
    The second case holds from the release that pairs the registry's admin keys, which brings in
    protocol version V111 ([version list](../../crates/core/src/protocol/versions.rs)).
  - `engine admin` adds that half to an instruction, an admission or a secrets bundle only with
    `--pq-key-file`.
  - `deliver-secrets` on a Ledger signs the bundle as typed data, which the release before cannot
    read either.
  - Two conditions decide what the release before can still do:
    - no configuration names the key;
    - secrets are delivered from a key file without `--pq-key-file`.

    While both hold, a member on the release before takes a turn from this one. A rollback to the
    release before then follows [Roll back](#roll-back) as any other.
  - Once a configuration names the key, the release before cannot read that holder's challenge, nor
    a bundle or an admission that carries the ML-DSA-65 half. **A rollback to the release before
    then goes through [New keys](key-recovery.md#new-keys), never a `predecessor` file**, with the
    secrets delivered again by the release before's `engine admin`.

    Once the log records the key's id, it activates protocol version V108
    ([version list](../../crates/core/src/protocol/versions.rs)), which the release before cannot
    replay, so no rollback to it is possible.
- **The release that brings in the PQ-covered log writes `pq`, `mac` and `signer` entries into the
  log.** A `pq` seal is a log entry in which the enclave signs, with ML-DSA-65, every command up to
  and including the command whose sequence number it names. A journal MAC is a message
  authentication code that the enclave writes into its own log at the end of every batch, under a
  key that only it holds.
  - A follower on an earlier release rejects each of them as a message that is no log entry, so it
    stops following. An earlier release can read neither a log nor a handover's tail that holds
    them.
  - A release on it follows one on an earlier release. It treats that operator's tip as final until
    its signing key's first seal, and receives the keys from one by handover.
  - For a release that crosses this one alone, the order is the reverse of hybrid TLS's.
    1. With rotation on, approve the release for every candidacy, as step 0 above describes.
    2. Upgrade every member and standby while the current operator still runs the earlier release.
       They keep following it.
    3. Upgrade the current operator last, by [Upgrade to a new release](#upgrade-to-a-new-release),
       or, with rotation on, by
       [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator).

    With rotation on, every member and standby must run this release before any member on it takes a
    turn, so finish within one turn. A member on the earlier release cannot follow one on it, nor
    take the turn from it. The current operator stops commands under Critical `liveness_unconfirmed`
    while too few members confirm.
  - A release that crosses both this one and hybrid frames follows the bullet on hybrid frames:
    relaunch on new keys, or accept the `liveness_unconfirmed` outage until every member has moved.
    Neither order avoids a stall then, since hybrid frames need the operator first and this release
    needs the members first.
  - Staging and the launch log start fresh on one release that carries both, so this order binds
    only later upgrades. Do not plan a wave that crosses both by handover.
  - **Never start a release with the PQ-covered log directly on a log that an earlier release
    wrote.** The start finds no journal MAC of its own in such a log. What it does then depends on
    the log's newest segments:
    - When they hold no checkpoint that the vault holds, the start rejects the log under Critical
      `log_tail_unauthenticated`, and changes nothing.
    - When they hold such a checkpoint, the start silently cuts every entry after that checkpoint,
      including the earlier release's acknowledged commands. When the posted log head names a later
      sequence number, it cuts nothing and rejects the log in the same way.

    A log reaches the release only through a handover, whose sealed keys name the final checkpoint
    that the earlier release handed over.
  - A rollback to a release from before it cannot go by handover, since that release cannot read the
    log. It needs a relaunch, as a protocol version rollback does.
- **The release that brings in checkpoint v3 changes the log and the vault's interface.**
  - Every command that it seals carries the `engine.command-origin.seal.v2` seal. Every checkpoint
    that it signs is `engine.checkpoint.v3`, and posts to the vault's checkpoint store, which the
    vault deploys itself.
  - An earlier release can read neither the log nor a handover's tail once the later release has
    written either. A rollback past it therefore needs a fresh log, and goes through
    [New keys](key-recovery.md#new-keys), never a handover.
  - A vault deployed before it has no checkpoint store, and a trading server on this release reads
    none. The launch vault deploys with the store, and staging redeploys its vaults.
  - A checkpoint's post costs about 25,000 gas more than before, since the store keeps every field
    that the enclave signs. That is 1,836,162 gas against 1,811,321 for a cold hybrid post, as
    `contracts/snapshots/Vault.json` measured them at that release.
  - Measure a post's gas with `cast receipt` on the first posts, and set
    `checkpoints.relayer_gas.min_balance` to match.
- **The release that brings in the challenge window changes the vault's constructor and when the
  vault pays.**
  - The vault's last constructor argument becomes the checkpoint store's terms. The store rejects a
    withdrawal or claim proven against a checkpoint inside its window. It caps withdrawals and
    distribution claims against young checkpoints.
  - Deploy the trading server's release and such a vault together. A trading server on this release
    reads each payout's times from the store's `payableFrom` and `uncappedFrom`, which a store from
    before it lacks. Against an earlier vault, its payouts endpoint gives `null` times, its claim
    answers give no `payable_from`, and it signs as before.
  - The launch vault deploys with the window and the cap, and staging redeploys its vaults.
  - A rollback to the release before keeps the vault, whose window and cap still apply. That
    release's payouts endpoint names no times. Every withdrawal waits the window, and one past the
    cap waits up to a day.
  - A post costs about 44,600 gas more, as the store indexes each posting for the exit's search
    (1,880,770 gas for a cold hybrid post).
  - A withdrawal against a young checkpoint costs about 86,200 gas more, as it reads the cap's 25
    hourly buckets (1,850,285 for a cold hybrid one). Both figures are in
    `contracts/snapshots/Vault.json`.
  - Set `checkpoints.relayer_gas.min_balance` from the first posts' receipts.
- **The release that pairs the registry's admin keys, which brings in protocol version V111, changes
  the registry's and the schedule's interfaces and events.** The
  [version list](../../crates/core/src/protocol/versions.rs) describes each version.
  - `register`, `installOperator`, `adopt`, `operatorInEffect`, `candidateOf` and the lens's rows
    accept or give the ML-DSA-65 key id. `Elected`, `OperatorInstalled` and `RotationSetAdopted`
    carry it.
  - A trading server on this release therefore matches no event of a registry or schedule deployed
    from earlier code, and reads none of their answers.
  - Deploy the registry with its staking contract, the schedule and the lens from this release, with
    every contract that names them. Point every configuration at them before a trading server on
    this release runs. The alpha and staging deploy them fresh, as
    [Deploy the contracts](#deploy-the-contracts) describes.
- **The release that brings in the replay dispute's guest changes the registry, the release manifest
  and the checkpoints.**
  - The registry deploys a `ReleasePrograms` contract, which holds each release's guest program
    hash. A registry deployed from earlier code has none, so
    [Record the release's guest](#record-the-releases-guest) cannot run against it.
  - The launch keeps the alpha's registry, as [the vault move](vault-move.md) describes. The
    alpha's registry must therefore be deployed from this release's contracts or a later release's.
    Staging redeploys its contracts.
  - The release manifest carries a `[guest]` table, which an earlier `engine-verify` rejects as an
    unknown key. Move `engine ct-watch` and the console's browser verifier to this release first.
  - While no turn is current, every checkpoint names the sealed keys' release. A release before
    this one refuses such a checkpoint when it replays the log. Members, standbys and `engine
    watch` log watchers therefore move to this release before the operator does. Anyone who
    replays the public log with `engine replay` needs this release or a later one.
  - A rollback past this release needs a fresh log, and goes through
    [New keys](key-recovery.md#new-keys), never a handover.
- **The release that brings in wrapped requests changes what its attestation and its keys hold.**
  Its attestation is a v3 bundle, which binds the enclave's X-Wing encryption key, and its keys
  carry that key's seed.
  - An earlier `engine verify-attestation`, `engine ct-watch` or browser verifier rejects a v3
    bundle. So does an earlier `engine replay`, `engine verify-response` or `engine verify-frames`
    run with `--attestation`, so anyone who runs them needs this release or a later one.
  - Before the current operator upgrades, move `engine ct-watch` to this release and ship a console
    build that carries this release's browser verifier. Both read v2 and v3 bundles.
  - A member, a standby or an `engine watch` log watcher on an earlier release cannot read the
    operator's v3 attestation either. It keeps following an operator that it already follows at the
    same origin. After a restart, or at another origin, it cannot start following. A log watcher
    that cannot follow cannot challenge a false checkpoint.
  - As a successor, this release receives the keys from a running release from before it and adds a
    new encryption key. As a holder, it rejects a successor from before it.
  - Upgrade every member, standby and `engine watch` log watcher first, then the current operator.
    With rotation on, finish before the next turn boundary. A member on this release follows an
    operator on the earlier one, and reads its v2 attestation.
  - **A rollback to a release from before wrapped requests therefore goes through
    [New keys](key-recovery.md#new-keys), never a `predecessor` file.**
  - Leave `api.require_wrapped` off until a console build that wraps every request is live. The
    setting rejects every client that does not wrap.
- **Staging is not yet running.** [Staging](#staging) runs each release for 24 hours before
  production does, once its host is in place. Until then, run each procedure against a testnet vault
  first. The steps are the same.

## Prepare a release

Use this procedure before any deployment or upgrade. The release workflow builds a release's files
from a tag of `main` and publishes them as a draft GitHub release, as
[Release](../../image/README.md#release) in the image's README describes. None of the steps below
touches a live system, but a tag and a published release need the owner's approval.

1. **Set the configurations.** Through a pull request, set every value that carries an `OWNER` or
   `REPLACE` marker, and delete each marker comment as you set its value. The values are in
   `config/release/production.toml`, staging's configurations in `config/release/`, and
   `config/production-genesis.toml`.

   - **What ships.** The release ships every file in `config/release/`, including an operator
     candidate's. For a first deployment, the contracts' addresses are the ones that
     [Deploy the contracts](#deploy-the-contracts) plans.
   - **What CI checks.** CI loads each configuration as a production build does. It holds staging to
     production's values, as [Staging](#staging) describes. The exceptions are staging's chain, its
     contracts, accounts and providers, its archive's bucket, its domain, its CPU floor, the proxy
     in front of its guests' APIs and its rotation switch.
   - **Staging members.** CI holds each staging member to `staging.toml`, apart from its admin key,
     API name and relayers.
   - **Production.** CI holds production to [production-node.toml](production-node.toml) in the same
     way, apart from the host's product names, the rotation contracts and `[snapshots]`.
   - **Shared values.** A value decided for every operator, such as `confirmations`, therefore
     changes in `production-node.toml` too. It keeps its marker there until every operator has set
     it.
   - **The archive.** The `[archive]` values name a bucket that the owner sets up first, as
     [Log archive](log-archive.md) describes.

   Confirm that no marker is left on `main`:

   ```shell
   grep -nE '# (OWNER|REPLACE)' config/release/*.toml config/production-genesis.toml
   ```

   The command prints nothing when every value is set. The release workflow rejects a tag while any
   marker is left.

   While production is not fully specified, a staging pre-release needs only staging's own
   configuration files, `config/release/staging*.toml`, free of markers.

   Tag the commit `v<MAJOR>.<MINOR>.<PATCH>-rc.<N>` instead of the plain version, as
   [Make a staging pre-release](../../image/README.md#make-a-staging-pre-release) describes. That
   publishes a draft pre-release with the image, the verifier and `release-staging.toml`, and no
   production files.

   The release configurations leave `[snapshots]` out. Its `trusted_signers` names the enclave's
   pair, its address and its ML-DSA-65 key id, which do not exist until a first release starts.
   Unpinned, every start would replay the whole log, and also rebuild the history index from it.

   - **In each later release while rotation is off** (`operator.rotation_enabled = false`), add the
     section from [production-node.toml](production-node.toml) to each configuration.
   - **Set `trusted_signers`** to `[{ address = "$SIGNER", pq_key_id = "$PQ_KEY_ID" }]`. That is the
     pair that the configuration's own running release attests, and that the upgrade carries over.
     Take it as
     [The trading server's attested key and its pin](reference.md#the-trading-servers-attested-key-and-its-pin)
     describes. The new release then restarts from its caches.
   - **A recovery cache, history head or catalog head** counts only when both halves of its
     signature verify under a pinned pair.
   - **Staging's pair differs from production's.** A key that changes, by a promotion or new keys,
     needs a release that pins the new pair.

   A configuration with `operator.rotation_enabled = true` leaves `[snapshots]` out. A rotation-set
   member with `[snapshots]` recovers from disk at its turn instead of starting from its replica
   ([operator-candidate.md](operator-candidate.md)).

2. **Soak the commit.** Choose the `main` commit you intend to release. Its CI run must have passed,
   and that run must be a push to `main`, the nightly run or a manual run, because only those run
   every job. On that commit, run the soak test against the live venues:

   ```shell
   scripts/dev-venue-load.sh --soak
   ```

   The soak passes when it ends with `test result: ok`, with no market left without a price for
   longer than 10 seconds while connections are dropped. **If the soak fails, stop. The commit is
   not fit to release.**

   Then run the trading server's soak in a quiet window. It runs for eight hours at ten times launch
   flow on the launch book, with each feed fault in turn. It restarts from the newest daily snapshot
   every two hours. `<dir>` is a directory on a disk with room for its log:

   ```shell
   SOAK_DIR=<dir> nice scripts/dev-soak.sh 2>&1 | tee soak-report.txt
   ```

   The soak passes when every interval's report ends `verdict PASS` and the run ends with
   `test result: ok`. **If it fails, stop. The commit is not fit to release.** Keep the report for
   the release notes, and delete `<dir>` once it is saved.

3. **Run the release as a dry run** on the commit, where `<sha>` is the commit:

   ```shell
   gh workflow run release.yaml -f commit=<sha>
   ```

   The dry run builds the image, the browser verifier, the replay dispute's guest and the protocol
   papers twice each, compares the builds, and writes the configurations and `release.toml`. It
   publishes nothing.

   The run passes when it succeeds and reports no warning. A warning names what would reject the
   tag, such as a marker left in a configuration. The run's summary shows the manifest and the
   release notes, and its `release` artifact holds the files.

4. **Tag the commit.** The owner must approve the tag and its version, `v<MAJOR>.<MINOR>.<PATCH>`,
   starting at `v0.1.0`:

   ```shell
   git tag v<version> <sha>
   git push origin v<version>
   ```

   The release workflow rejects the tag unless it names a commit of `main` whose CI run passed, as
   step 2 describes, and the configurations carry no marker. It then builds and checks the files as
   the dry run did, gives each one a GitHub artifact attestation, and creates a draft release.

   If the workflow rejected the tag only because the commit's CI run had not finished, re-run the
   workflow once that run has passed. For any other rejection, fix the cause on `main`, and tag the
   fixed commit with the next version.

5. **Publish the release.** Review the draft's files and notes, add the soak report to the notes,
   and publish it.

   The owner must approve publishing the release.

6. **Rebuild the image on the host,** in a clone of the repository, where `<dir>` is a new output
   directory and `<release>` holds the release's files:

   ```shell
   git fetch origin main --tags
   gh release download v<version> --repo monkey-trading/engine --dir <release>
   scripts/build-image.sh --ref v<version> --no-cache <dir>
   diff <dir>/SHA256SUMS <release>/SHA256SUMS
   ```

   The builds match when `diff` prints nothing. **If they differ, stop. The image is not
   reproducible from the tag, and the host must not boot it.** Then, in the same clone, check each
   file's attestation, and the files against their sums:

   ```shell
   for file in <release>/*; do
     gh attestation verify "$file" --repo monkey-trading/engine --deny-self-hosted-runners \
       --signer-workflow monkey-trading/engine/.github/workflows/release.yaml \
       --source-ref refs/tags/v<version>
   done
   (cd <release> && sha256sum -c SHA256SUMS engine-verify.SHA256SUMS engine-guest.SHA256SUMS)
   ```

   Every file verifies and every sum prints `OK`. A tag runs its own commit's release workflow, so
   also check that the tag's commit is on `main`:

   ```shell
   git merge-base --is-ancestor v<version> origin/main && echo "on main"
   ```

   The command prints `on main`. **If any check fails, stop.**

7. **Take the environment's configuration.** The procedures below call it `node.toml`. Copy the
   release's `production.toml` to it, or in staging the member's own file, `staging.toml` for A,
   `staging-b.toml` for B or `staging-c.toml` for C. Its SHA-256 is the configuration's entry in
   the release's `release.toml`, or in staging's `release-staging.toml`, and is `$CONFIG_HASH`, the
   second argument of `setCurrentRelease`:

   ```shell
   cp <release>/production.toml node.toml
   sha256sum node.toml
   ```

   **Do not edit the file. A single changed byte makes another release.**

8. Before the new release goes live, ship a console build that pins the new `release.toml` beside
   the previous release's. The attestation binds the configuration, so a console that does not pin
   the new manifest rejects the new trading server. Pin a previous release's manifest only if that
   release has the hybrid identity.

9. If a previous release is running, copy its log off it now, as
   [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it)
   describes. The successor starts from that log.

10. **Take the release's guest program hash.** `engine-guest.program` holds it, and the `[guest]`
    table of `release.toml` names the same hash. It is `$PROGRAM` in
    [Record the release's guest](#record-the-releases-guest):

    ```shell
    PROGRAM=$(cat <release>/engine-guest.program)
    grep -F "program = \"$PROGRAM\"" <release>/release.toml
    ```

    The second command prints the line of `release.toml` that names the hash.

## Record the release's guest

Use this procedure when a release is named, approved or installed, and when
`release_program_missing` fires.

A replay dispute proves a step of a checkpoint's commands with the guest of the release that made
the checkpoint. The operator registry's `ReleasePrograms` contract holds each release's guest
program hash. The timelock records it once for each release, and a recorded program never changes.

1. Set the release's values and the call. `$DIGEST` is the launch digest in the release's
   `measurement.json`, and `$CONFIG_HASH` is the SHA-256 of the release's node configuration.
   `$PROGRAM` is the program hash that the release manifest's `[guest]` table names.

   ```shell
   PROGRAMS=$(cast call $REGISTRY 'releasePrograms()(address)' --rpc-url $RPC)
   TARGET=$PROGRAMS
   DATA=$(cast calldata 'recordProgram(bytes,bytes32,bytes32)' $DIGEST $CONFIG_HASH $PROGRAM)
   ```

   The first command prints the address of the `ReleasePrograms` contract.

2. Schedule the call. When the release is being named, approved or installed, add the call to
   that batch, as
   [Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch)
   describes. The batch's other call is `setCurrentRelease`, `setReleaseApproval` or
   `installOperator`.

   For a release that is already named, schedule the call alone, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes.

   **Changes the live system.** The owner must approve this contract call, and the multisig signs
   the schedule and the execute.

3. After the execute, confirm the record:

   ```shell
   cast call $PROGRAMS 'programOf(bytes32)(bytes32)' $(cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)) --rpc-url $RPC
   ```

   The command prints `$PROGRAM`. `release_program_missing` resolves at the trading server's next
   read of the record, within 10 minutes.

Recording the program that a release already has changes nothing, so a later batch for the same
release may carry the call again. If the call reverts with `ProgramRecorded`, the release already
has another program. A program recorded in error needs a new release, which a new configuration
hash makes. Stop and tell the owner.

## Deploy the contracts

Use this procedure once, before the first deployment. **Changes the live system.** The owner must
approve each deployment. The constructor values are in
[production-deployment.toml](production-deployment.toml).

**Plan the addresses after step 2, before step 3.** The first release's configuration names the
vault, the minter, the registry, its staking contract, the registry lens, and the contracts that
[Deploy the rotation contracts](#deploy-the-rotation-contracts) deploys. Each address must therefore
be known before the release is prepared.

The release itself does not exist when the registry deploys. Step 5 gives the registry a placeholder
release, and [Move the registry to the first release](#move-the-registry-to-the-first-release)
replaces it.

Deploy the ten contracts on Arbitrum from one deployer account that sends nothing else in between.
Deploy them in this order:

1. the vault;
2. the minter;
3. the registry;
4. the log heads;
5. the seed receiver;
6. the operator schedule;
7. the parameter vote;
8. the fault proof;
9. the input proof;
10. the registry lens.

`<deployer>` is that account's Foundry keystore name. Compute the ten addresses in that order from
the account's address and its next nonce:

```shell
DEPLOYER=$(cast wallet address --account <deployer>)
NONCE=$(cast nonce $DEPLOYER --rpc-url $RPC)
for i in 0 1 2 3 4 5 6 7 8 9; do cast compute-address $DEPLOYER --nonce $((NONCE + i)); done
```

The vault names the fault proof and the input proof as its dispute contracts in its constructor.
The vault's deployment therefore needs their addresses, the eighth and the ninth in that order. Set
`FAULT_PROOF` and `INPUT_PROOF` to them now.

- **The MONKEY token.** The minter deploys the token itself, at
  `cast compute-address <minter address> --nonce 1`.
- **The staking contract.** The registry deploys its staking contract itself, at
  `cast compute-address <registry address> --nonce 1`.
- **The seed relay** is on Ethereum, at the address that
  [Deploy the relay and receiver](seed-relay.md#deploy-the-relay-and-receiver) computes.

Write each address into `config/release/production.toml` before the release is tagged, as step 1 of
[Prepare a release](#prepare-a-release) describes. The release configuration names the schedule, the
vote and the fault proof, since without them the release mirrors no turn.

- `custody.vault`, `custody.evm.minter` and `custody.evm.staking.registry.contract`;
- `custody.evm.staking.contract`, the staking contract;
- `log_heads.contract`, and `seed_relay.receiver` and `seed_relay.relay`;
- `custody.evm.staking.registry.lens`, the registry lens, through which `GET /v1/operators` reads
  the operator list and without which that route answers 404;
- `custody.evm.staking.registry.schedule`;
- `custody.evm.staking.registry.vote.contract`, with its `restriction_ttl`;
- `custody.evm.staking.registry.fault_proof.contract`, with its `penalty`;
- `checkpoints.input_proof`, the input proof, whose allowed lag the trading server reads at each
  start;
- `custody.sub_accounts.factory` and `custody.sub_accounts.init_code_hash`, from step 7, beside the
  code hashes the release configurations already pin.

After each deployment, check that the address it printed is the planned one. **If one differs,
stop.** The release's configuration names a contract that does not exist, and the release must be
prepared again before the registry records it.

1. Deploy an OpenZeppelin `TimelockController`, with `[timelock] min_delay` as its delay and the
   deployment's multisig as its proposer. The delay must not be zero. Grant the executor and
   administrator roles deliberately. Once the timelock is set up, leave it administering itself.

   **The vault checks only that the timelock has code and a delay above zero. That check cannot show
   that the contract is the intended OpenZeppelin implementation, or that its roles belong to the
   intended multisig, so verify both yourself.** Later changes to the delay or the roles go through
   the timelock's own governance. Keep the intended delay and proposer policy.

2. Deploy the vault's ML-DSA-65 verifier, from any account but the deployer, whose nonces the plan
   above fixes. The vault checks each checkpoint's and withdrawal's ML-DSA signature through it.
   From `contracts/` in a checkout of the release's commit, deploy four contracts in this order:

   - the Keccak-f[1600] helper, as its runtime stands, which the verifier binds by code hash
     (4,716,322 gas on Anvil):

     ```shell
     RUNTIME=$(tr -d '\n' < src/pq/f1600/f1600_170.hex)
     cast send --rpc-url $RPC --account <account> --create 0x61$(printf '%04x' $(( ${#RUNTIME} / 2 )))8061000b5f395ff3$RUNTIME
     cast keccak $(cast code <helper address> --rpc-url $RPC)
     ```

     The hash is `0x4afb4435879cdf8e50474c7aab2bc3a679caed432550ad6dba64f509309a817b`;
   - the verifier, ZKNoxHQ/ETHDILITHIUM's ML-DSA-65 verifier at `4c370bb`, vendored in
     `src/pq/zknox/` (5,242,460 gas):

     ```shell
     forge create src/pq/zknox/ZKNOX_dilithium65.sol:ZKNOX_dilithium65 --rpc-url $RPC --account <account> --broadcast --constructor-args <helper address>
     ```

   - the key store, which expands each key on chain into the blob the verifier reads (2,044,195
     gas):

     ```shell
     forge create src/pq/PqKeyStore.sol:PqKeyStore --rpc-url $RPC --account <account> --broadcast --constructor-args <helper address>
     ```

   - `PqVerifier` over the two (349,011 gas):

     ```shell
     forge create src/PqVerifier.sol:PqVerifier --rpc-url $RPC --account <account> --broadcast --constructor-args <verifier address> <key store address>
     ```

   The verifier and the key store revert with `BadHelper` when the helper's code is not the pinned
   one. Set `PQ_KEY_STORE` to the key store's address and `PQ_VERIFIER` to `PqVerifier`'s, and check
   them before step 3:

   ```shell
   cast call $PQ_VERIFIER 'keyStore()(address)' --rpc-url $RPC
   cast call $PQ_VERIFIER 'verifier()(address)' --rpc-url $RPC
   ```

   The commands print `$PQ_KEY_STORE` and the verifier's address. Record each of the four parts'
   address and the commit you built it from in `[pq_stack]` of
   [production-deployment.toml](production-deployment.toml). A repoint's reviewer builds each part
   that it keeps at that commit.

3. Deploy the exit verifier's blueprint from step 2's account, not from the deployer, so that the
   planned addresses still hold. The blueprint's code is the byte `0xfe` followed by
   `ExitVerifier`'s creation code. The leading byte is an invalid instruction, so any call to the
   blueprint fails. Run the following from `contracts/`:

   ```shell
   BLUEPRINT=fe$(forge inspect src/ExitVerifier.sol:ExitVerifier bytecode | cut -c 3-)
   cast send --rpc-url $RPC --account <account> \
     --create 0x61$(printf '%04x' $(( ${#BLUEPRINT} / 2 )))8061000b5f395ff3$BLUEPRINT
   ```

   `<account>` is step 2's Foundry keystore name. Set `EXIT_VERIFIER_BLUEPRINT` to the contract
   address that the command prints, and check the blueprint's code:

   ```shell
   cast keccak $(cast code $EXIT_VERIFIER_BLUEPRINT --rpc-url $RPC)
   ```

   The command prints `EXIT_VERIFIER_BLUEPRINT_CODEHASH` from `src/Vault.sol` at the release's
   commit. The vault copies the creation code out of the blueprint and creates its exit verifier
   from it. It first checks the blueprint's code against that hash, which its own code fixes.

   Then deploy `Vault`, with these constructor arguments in this order:

   1. the USDC token;
   2. the signer's address, a placeholder until step 5 of [First deployment](#first-deployment),
      "Register the signing key", registers the enclave's with `setSigner($SIGNER, $PQ_KEY_ID)`;
   3. the signer's PQ key id, a placeholder until the same step registers the enclave's;
   4. `$PQ_VERIFIER`;
   5. `$EXIT_VERIFIER_BLUEPRINT`;
   6. the timelock;
   7. the multisig, as guardian;
   8. the exit's timings. They are the tuple of the `[vault]` values `exit_period`, `claim_window`
      and `stale_after`, written `(1209600,2592000,86400)` for `forge create`;
   9. the checkpoint store's terms. They are the tuple of the `[vault]` values `stamp_tolerance`,
      `challenge_window`, `young_cap_bps` and `young_for`, the planned address of the vault's holds,
      and `max_interval`, written `(900,3600,1000,86400,$HOLDS,1048576)` for `forge create`;
   10. as the last argument, the vault's dispute contracts. The list holds the planned fault proof,
       input proof and availability contract, written `"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY]"`.

   **The placeholders must be an address whose private key nobody holds, and a key id that no ML-DSA
   key hashes to.** Until the enclave's pair replaces it, the placeholder pair is the only one whose
   checkpoints the vault accepts. Its keys could post a root of their own, and pay themselves any
   USDC deposited. Once the minter follows the vault, they could also mint the MONKEY that the
   schedule has released and no claim has minted.

   Derive both from public phrases, so that nobody can have chosen them with a key:

   ```shell
   PLACEHOLDER=$(cast to-check-sum-address 0x$(cast keccak 'vault placeholder signer' | cut -c 27-66))
   PLACEHOLDER_PQ=$(cast keccak 'vault placeholder ML-DSA key')
   ```

   Pass `$PLACEHOLDER` and `$PLACEHOLDER_PQ` as the signing key pair. The vault creates its exit
   verifier, its checkpoint store and its deposit counter itself, at the vault's CREATE nonces 1, 2
   and 3. `cast compute-address $VAULT --nonce 2` gives the store's address, and
   `cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC` reads it.

   The deposit counter, `DepositInputs`, keeps a count and a running hash of the vault's deposits.
   The input proof holds each checkpoint's count of deposits to that record.
   `cast compute-address $VAULT --nonce 3` gives the counter's address, and
   `cast call $VAULT 'depositInputs()(address)' --rpc-url $RPC` reads it.

   The store holds the dispute contracts. These commands read them back through the vault. Each
   prints `true` from the vault's deployment on, whatever is deployed at the address:

   ```shell
   cast call $VAULT 'isDisputeContract(address)(bool)' $FAULT_PROOF --rpc-url $RPC
   cast call $VAULT 'isDisputeContract(address)(bool)' $INPUT_PROOF --rpc-url $RPC
   ```

   Steps 6 and 7 of [Deploy the rotation contracts](#deploy-the-rotation-contracts) check the two
   addresses.

   - **The store's records.** The store records every checkpoint with its signing key, and the block
     time at which it was posted.
   - **The timestamp tolerance.** The store rejects a checkpoint whose timestamp is more than
     `stamp_tolerance` seconds from the block's time, 900 at launch.
   - **The challenge window.** A checkpoint is settled once `challenge_window` seconds have passed
     since its posting, 3,600 at launch, and no challenge holds it or an earlier checkpoint. A
     withdrawal, a distribution claim or a MONKEY claim pays only against a settled checkpoint.
   - **The cap on young checkpoints.** Withdrawals and distribution claims against checkpoints
     younger than `young_for` seconds, 86,400 at launch, take at most `young_cap_bps` of the vault's
     USDC per rolling 24 hours, 1,000 at launch. Each payment counts for 24 to 25 hours.
   - **The exit** takes the latest settled checkpoint. Its period counts from the posting of the
     latest checkpoint whose window has passed.
   - **The interval cap.** The store rejects a checkpoint that covers more than `max_interval`
     instructions after its parent, 1,048,576 at launch. A replay dispute therefore narrows a
     checkpoint's instructions to one in at most five rounds of 16.

   The constructor reverts in these cases:

   - `NoPqKey`, for a zero key id;
   - `ZeroAddress`, when `$PQ_VERIFIER` has no code;
   - `WrongExitVerifierBlueprint`, when `$EXIT_VERIFIER_BLUEPRINT` holds other code than the
     blueprint that the vault's code pins;
   - `InvalidGovernance`, when the timelock has no code or no delay;
   - `InvalidExitSchedule`, when the exit period is no longer than the delay or the challenge
     window;
   - `InvalidExitSchedule` too, when the claim window or the staleness limit is zero, or when the
     staleness limit is longer than the exit period;
   - `InvalidStampTolerance`, when the timestamp tolerance is under 60 seconds or over 2,592,000 (30
     days);
   - `InvalidChallengeTerms`, when the window is under 1 second or over 43,200 (12 hours), or
     when the share is 0 or over 10,000;
   - `InvalidChallengeTerms` too, when `young_for` is not longer than the window, or is over 604,800
     (7 days);
   - `InvalidMaxInterval`, when the interval cap is 0 or over 1,048,576.

   A new vault starts empty. No balance, accepted root or used nonce carries over from another
   vault. The trading server reads the new vault's signer epoch, the vault's numbered period under
   one signing key pair, and reconciles against it before it releases any withdrawal authorisation.

4. Deploy `MonkeyMinter`, MONKEY's only minter for good, with the timelock, the `[minter]` value
   `period_budget`, and the file's `start` in seconds since the Unix epoch.

   - **The token.** The minter deploys the MONKEY token, capped at `2 x 26,280 x period_budget`.
   - **The schedule.** It never mints more in total than the emission schedule from `start` has
     released by the block's time. The schedule releases each ten-minute period's budget once the
     period ends, halved every 26,280 periods.
   - **Neither value can change.** The trading server accepts only the emission schedule that step 8
     of [First deployment](#first-deployment) signs with both.
   - **Settle the opening day before this step.** If `start` passes before step 8 is sequenced,
     emissions can start only from a new deployment, as step 8 says.
   - **The constructor reverts** with `InvalidGovernance` when the timelock has no code or no delay.
     It reverts with `InvalidPeriodBudget` for a budget of zero, or one whose cap would not fit 128
     bits. It reverts with `InvalidEmissionsStart` for a start after the year 9999, such as one in
     milliseconds.
   - **It mints nothing** until the timelock names the vault in step 6.

   Run this from `contracts/` in a checkout of the release's commit. `1798761600` is the proposed
   opening day, 2027-01-01T00:00:00Z, which the owner has still to confirm. Use the file's `start`
   once it is confirmed.

   ```shell
   forge create src/MonkeyMinter.sol:MonkeyMinter --rpc-url $RPC --account <deployer> --broadcast --constructor-args $TIMELOCK 100000000000000000000000 1798761600
   ```

   Set `MINTER` to the address that the command prints, which must be the planned one.

5. Deploy `OperatorRegistry`, with these constructor arguments in this order:

   - the MONKEY token that the minter deployed in step 4, whose address
     `cast call $MINTER 'monkey()(address)' --rpc-url $RPC` prints;
   - the `[staking]` values `cooldown` and `epoch`, in seconds, as `cooldownSeconds_` and
     `epochSeconds_`, with which the registry deploys the `Staking` contract. The registry also
     deploys `TurnHolding`, which processes the turns for `holdsTurn`, and `RegistrationCheck`, which
     checks both halves of a registration. Neither takes an argument;
   - the timelock;
   - the initial operator, which is the operator's admin key pair. The pair is the address of the
     key that `operator.public_key` names, and the PQ key id of the ML-DSA-65 key that
     `operator.pq_public_key` names, `jq -r .key_id <operator pq key file>`. Give it a placeholder
     launch digest and configuration hash, since the first release does not exist yet (see below);
   - the current parameters, which are the launch values that
     [How the operator is chosen](operator-candidate.md#how-the-operator-is-chosen) lists. Give them
     as the tuple of `[registry.parameters]`, in this order:
     - the epoch length and the finality margin, in seconds;
     - the eligibility and the quorum, in basis points, where a basis point is a hundredth of a
       percent;
     - the candidate cap;
     - the minimum self-bond, in MONKEY base units;
     - the liveness timeout, in seconds;
   - the lowest and the highest value that the timelock may later set for each parameter, as the
     tuples of `[registry.minimums]` and `[registry.maximums]`, in the same order. The owner decided
     them, and they cannot change once the registry is deployed.

     The self-bond's three values are shares of MONKEY's maximum supply, `2 x 26,280 x` the minter's
     `period_budget`. That supply is 5,256,000,000 MONKEY at the launch budget. The self-bond is
     5,256,000 MONKEY at launch, 525,600 as the lowest and 52,560,000 as the highest.

   The constructor reverts in these cases:

   - `InvalidGovernance`, when the timelock has no code or no delay;
   - `ZeroAddress`, when the initial admin key is zero;
   - `NoPqKey`, when its PQ key id is zero;
   - `InvalidBounds`, when the bounds are not valid;
   - `ParameterOutOfBounds`, when a parameter lies outside them;
   - `InvalidLaunchDigest`, unless the launch digest is 48 bytes long.

   The registry records the release of its initial operator, and its candidate identity is the admin
   key's own address. Give it a placeholder release that no enclave runs, derived from public
   phrases so that nobody chose it:

   ```shell
   PLACEHOLDER_DIGEST=0x$(cast keccak 'registry placeholder digest' | cut -c3-)$(cast keccak 'registry placeholder digest tail' | cut -c3-34)
   PLACEHOLDER_CONFIG_HASH=$(cast keccak 'registry placeholder configuration')
   ```

   The digest is 48 bytes, as a launch measurement is. Set `MONKEY` to the token's address, then
   deploy the registry with the operator's admin key pair, the placeholder release and the values of
   [production-deployment.toml](production-deployment.toml). The cooldown comes before the epoch,
   the reverse of the order in `[staking]`:

   ```shell
   MONKEY=$(cast call $MINTER 'monkey()(address)' --rpc-url $RPC)
   forge create src/OperatorRegistry.sol:OperatorRegistry --rpc-url $RPC --account <deployer> --broadcast --constructor-args $MONKEY 2419200 86400 $TIMELOCK "(<admin key>,<admin pq key id>,$PLACEHOLDER_DIGEST,$PLACEHOLDER_CONFIG_HASH)" "(1209600,86400,100,2500,25,5256000000000000000000000,259200)" "(691200,3600,10,1000,3,525600000000000000000000,86400)" "(2592000,604800,1000,5000,100,52560000000000000000000000,604800)"
   ```

   Set `REGISTRY` to the address that the command prints, which must be the planned one, and check
   the current parameters and both bounds against the file:

   ```shell
   cast call $REGISTRY 'parameters()(uint64,uint64,uint16,uint16,uint16,uint256,uint64)' --rpc-url $RPC
   cast call $REGISTRY 'minimums()(uint64,uint64,uint16,uint16,uint16,uint256,uint64)' --rpc-url $RPC
   cast call $REGISTRY 'maximums()(uint64,uint64,uint16,uint16,uint16,uint256,uint64)' --rpc-url $RPC
   ```

   While rotation is off, the placeholder changes nothing. The vault names its own release, which
   [First deployment](#first-deployment) sets. The registry's operator release must equal the
   vault's before rotation turns on, and
   [Move the registry to the first release](#move-the-registry-to-the-first-release) makes it so.

   `Staking` takes reservations and slashes only from a contract that the vault the registry follows
   names in `isDisputeContract(address)`. This vault names the fault proof and the input proof. They
   are therefore the only contracts that can slash stake while the registry follows the vault.

6. Through the timelock, set the vault's registry with `setRegistry(address)` and the minter's vault
   with `setVault(address)`, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes.

   - The vault's registry can be set only once.
   - The minter accepts only a vault under the same timelock. It moves to another vault only once
     the guardian has retired the current vault's signing key.
   - The registry names the vault with the schedule, in step 4 of
     [Deploy the rotation contracts](#deploy-the-rotation-contracts).

7. Deploy `SubAccountFactory` from any account but the deployer, whose nonces the plan above fixes.
   It takes no constructor arguments and has no owner, and its sub-accounts' addresses depend only
   on its own address and the clone init-code hash it reports:

   ```shell
   forge create src/SubAccountFactory.sol:SubAccountFactory --rpc-url $RPC --account <account> --broadcast
   cast call <factory address> 'cloneInitCodeHash()(bytes32)' --rpc-url $RPC
   cast keccak $(cast code <factory address> --rpc-url $RPC)
   cast keccak $(cast code $(cast call <factory address> 'implementation()(address)' --rpc-url $RPC) --rpc-url $RPC)
   ```

   Write the address to `custody.sub_accounts.factory` and the hash to
   `custody.sub_accounts.init_code_hash`. The last two hashes must be `factory_code_hash` and
   `implementation_code_hash`, which the release configurations pin from
   `contracts/test/fixtures/sub_account_code.json`. **If either differs, stop.** The factory was
   built from other source or settings, and the trading server will not start on it.

   A release that names them opens sub-accounts to customers. In protocol version V98 and later
   ([version list](../../crates/core/src/protocol/versions.rs)), the trading server records the
   factory in its log. A log that has recorded one rejects a configuration that names another.

## Deploy the rotation contracts

Use this procedure once, after [Deploy the contracts](#deploy-the-contracts) and before
[First deployment](#first-deployment). Several operators take daily turns from launch. The turns
need six more contracts:

- the log heads;
- the seed receiver;
- the seed relay;
- the operator schedule;
- the parameter vote;
- the fault proof.

The input proof, the vault's second dispute contract, deploys after the fault proof, and the
registry lens follows them.

**Changes the live system.** The owner must approve each deployment and each timelock call.

The constructor values are in [production-deployment.toml](production-deployment.toml). Rotation
stays off throughout. The timelock turns it on later, as
[Register the incumbent before rotation is turned on](operator-candidate.md#register-the-incumbent-before-rotation-is-turned-on)
describes.

Run the commands from `contracts/` in a checkout of the release's commit.

- `<deployer>` is the keystore name of the account that deployed the vault, the minter and the
  registry.
- `$VAULT`, `$REGISTRY`, `$TIMELOCK` and `$RPC` are set as [Variables](reference.md#variables)
  describes. `$L1_RPC` is an Ethereum provider.
- Each contract lands at the address that [Deploy the contracts](#deploy-the-contracts) planned for
  it, which the release's configuration already names.

1. **Deploy the log heads** on Arbitrum, naming the vault.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/LogHeads.sol:LogHeads --rpc-url $RPC --account <deployer> --broadcast --constructor-args $VAULT
   ```

   Set `LOG_HEADS` to the address that the command prints after `Deployed to:`, which must be the
   planned one.

2. **Deploy the seed receiver and the seed relay,** as steps 1 to 4 of
   [Deploy the relay and receiver](seed-relay.md#deploy-the-relay-and-receiver) describe, with the
   receiver deployed from `<deployer>` at its planned address.

   **Changes the live system.** The owner must approve each deployment.

   Set `SEED_RECEIVER` to the receiver's address on Arbitrum and `SEED_RELAY` to the relay's address
   on Ethereum.

3. **Deploy the operator schedule** on Arbitrum, with the registry, the seed receiver, the log heads
   and the `[schedule]` values.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/OperatorSchedule.sol:OperatorSchedule --rpc-url $RPC --account <deployer> --broadcast --constructor-args $REGISTRY $SEED_RECEIVER $LOG_HEADS "(140,40,3,200)" "(90,30,3,120)" "(140,60,5,256)" "(2,2,4)" 20 250
   ```

   The arguments after the three addresses are these:

   - the current heartbeat rule, its minimums and its maximums, each as the interval, the head
     tolerance, the missed slots and the held-head blocks;
   - the take window, as its slots, minimum and maximum;
   - the switch budget, in seconds;
   - Arbitrum's block time, in milliseconds.

   The constructor reverts with `InvalidLiveness` or `InvalidTakeWindow` when the values break the
   schedule's limits. Set `SCHEDULE` to the address that the command prints, which must be the
   planned one, and check it:

   ```shell
   cast call $SCHEDULE 'registry()(address)' --rpc-url $RPC
   cast call $SCHEDULE 'liveness()(uint64,uint64,uint16,uint16)' --rpc-url $RPC
   cast call $SCHEDULE 'takeWindow()(uint16,uint16,uint16)' --rpc-url $RPC
   ```

   The first command prints `$REGISTRY`, the second `140`, `40`, `3` and `200`, and the third `2`,
   `2` and `4`. The schedule creates its governance record and its standby check as it deploys.
   Set `RECORD` to the record and check both:

   ```shell
   RECORD=$(cast call $SCHEDULE 'governanceRecord()(address)' --rpc-url $RPC)
   cast call $RECORD 'schedule()(address)' --rpc-url $RPC
   cast call $RECORD 'vault()(address)' --rpc-url $RPC
   cast call $(cast call $SCHEDULE 'standbyCheck()(address)' --rpc-url $RPC) 'schedule()(address)' --rpc-url $RPC
   ```

   The commands print `$SCHEDULE`, `$VAULT` and `$SCHEDULE`.

4. **Name the vault and the schedule in the registry,** through the timelock, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes, with these values:

   ```shell
   TARGET=$REGISTRY
   DATA=$(cast calldata 'setCustody(address,address)' $VAULT $SCHEDULE)
   ```

   **Changes the live system.** The owner must approve this contract call, and the multisig signs
   the schedule and the execute.

   The call reverts in these cases:

   - `RotationActive`, while rotation is on;
   - `TurnsPending`, while a drawn turn of the schedule that the registry follows, or of the one
     that the call names, runs;
   - `EpochTooShort`, while the election epoch is shorter than a day;
   - `ZeroAddress`, for a vault with no code;
   - without a reason, for a contract that does not answer `checkpointSigner()`;
   - `VaultSignerLive`, when it would change the vault or the schedule of a registry whose vault's
     signing key the guardian has not retired, other than to name a first schedule;
   - `InvalidSchedule`, for a schedule built for another registry or over log heads that follow
     another vault, or for no schedule once one is named.

   Once it executes, `cast call $REGISTRY 'vault()(address)' --rpc-url $RPC` prints `$VAULT`, and
   `cast call $REGISTRY 'schedule()(address)' --rpc-url $RPC` prints `$SCHEDULE`.

   The timelock may move the registry to another vault and schedule later. It may do so only while
   rotation is off and no drawn turn of either schedule runs. It may do so only once the guardian
   has retired the signing key of the vault that the registry follows.

   **Never name another schedule for the same vault.** The input proof judges each checkpoint the
   vault holds against the schedule the registry names when the proof is submitted. A new schedule
   would make the vault's older checkpoints provable against contracts they never counted. A change
   of schedule goes with a move to a new vault.

5. **Deploy the parameter vote** on Arbitrum, over the schedule, with the `[parameter_vote]`
   windows.

   Each window must be at most the staking contract's unstake cooldown, which
   `cast call $STAKING 'cooldown()(uint256)' --rpc-url $RPC` prints, or the constructor reverts
   `WindowAboveCooldown`.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/ParameterVote.sol:ParameterVote --rpc-url $RPC --account <deployer> --broadcast --constructor-args $SCHEDULE 259200 3600
   ```

   Set `VOTE` to the address that the command prints, which must be the planned one.
   `cast call $VOTE 'schedule()(address)' --rpc-url $RPC` prints `$SCHEDULE`.

6. **Deploy the fault proof** on Arbitrum, naming the vault and the `[bond_burn]` share.

   The share is the part of a slashed self-bond that the fault proof holds for the member's appeal.
   The share is burned unless stakers uphold the appeal, as
   [Deploy the appeal contract](#deploy-the-appeal-contract) describes. A proven fault pays the
   prover only the rest. The share is 5,000 basis points, which is half. Nothing changes the share
   once the contract is deployed.

   This vault names no appeal contract. A held share therefore stays in the fault proof or the
   input proof until the vault lists one.
   [Release the alpha vault's held shares](#release-the-alpha-vaults-held-shares) says what that
   takes.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/FaultProof.sol:FaultProof --rpc-url $RPC --account <deployer> --broadcast \
     --constructor-args $VAULT 5000
   ```

   The constructor reverts with `InvalidBondBurn` for a share of 0 or of 10,000 basis points or
   more. The address that the command prints must be the planned `FAULT_PROOF`, which the vault
   named as a dispute contract when it deployed. Check that the vault answers for the fault proof,
   and that the fault proof holds the share:

   ```shell
   cast call $VAULT 'isDisputeContract(address)(bool)' $FAULT_PROOF --rpc-url $RPC
   cast call $FAULT_PROOF 'bondBurnBps()(uint16)' --rpc-url $RPC
   ```

   The commands print `true` and `5000`. **If the fault proof is at another address, the vault does
   not name it. Deploy the vault, and every contract that names the vault, again.**

   The vault's list is fixed at deployment. A dispute contract can be added to it only through the
   timelock.

   **If the fault proof prints another share, deploy the vault, and every contract that names the
   vault, again as well.** The share is fixed for the fault proof's life. The timelock could add a
   new fault proof to the vault's list, but the one with the wrong share would stay a dispute
   contract permanently.

   To name another dispute contract later, the timelock calls `addDisputeContract(address)` on the
   vault's checkpoint store. The address must have code, and nothing removes a dispute contract once
   it is named. Set `NEW_DISPUTE` to the new dispute contract's deployed address, and use these
   values:

   ```shell
   TARGET=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   DATA=$(cast calldata 'addDisputeContract(address)' $NEW_DISPUTE)
   ```

   - For a call of its own, follow
     [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock).
   - For a call that must take effect together with others, follow
     [Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch).
     The batch takes the same call as one entry:

     ```shell
     TARGETS="[$TARGET]"
     VALUES="[0]"
     PAYLOADS="[$DATA]"
     ```

   **Changes the live system.** The owner must approve this call. It reverts in these cases:

   - with `NotGovernance`, unless the timelock makes it;
   - with `NoCode`, for an address with no code;
   - with `AlreadyDisputeContract`, for an address that the vault already names.

   Once it executes, this command prints `true`:

   ```shell
   cast call $VAULT 'isDisputeContract(address)(bool)' $NEW_DISPUTE --rpc-url $RPC
   ```

7. **Deploy the input proof** on Arbitrum, naming the vault, the `[input_proof]` allowed lag and the
   `[bond_burn]` share.

   The input proof strikes a checkpoint whose counts of the chain events that the trading server
   mirrors disagree with the contracts that emitted them. It also strikes a checkpoint that leaves
   out an event emitted more than the allowed lag before the checkpoint's timestamp. The proposed
   allowed lag is 43,200 seconds, which is 12 hours, and the owner has still to confirm it. Nothing
   changes the lag once the contract is deployed.

   The input proof holds the same share of a slashed self-bond for an appeal as the fault proof.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/InputProof.sol:InputProof --rpc-url $RPC --account <deployer> --broadcast \
     --constructor-args $VAULT 43200 5000
   ```

   The constructor reverts with `InvalidAllowedLag` for a lag under 3,600 seconds, an hour, or over
   604,800 seconds, 7 days. It reverts with `InvalidBondBurn` for a share of 0 or of 10,000 basis
   points or more. The address that the command prints must be the planned `INPUT_PROOF`,
   which the vault named as a dispute contract when it deployed. Check it:

   ```shell
   cast call $VAULT 'isDisputeContract(address)(bool)' $INPUT_PROOF --rpc-url $RPC
   cast call $INPUT_PROOF 'vault()(address)' --rpc-url $RPC
   cast call $INPUT_PROOF 'allowedLag()(uint64)' --rpc-url $RPC
   cast call $INPUT_PROOF 'bondBurnBps()(uint16)' --rpc-url $RPC
   ```

   The commands print `true`, `$VAULT`, `43200` and `5000`. **If the input proof is at another
   address, the vault does not name it, and its proofs strike nothing.** Act as step 6 says for a
   fault proof at another address. **If the input proof prints another share, act as step 6 says for a
   fault proof with another share.**

   The trading server reads the allowed lag from the contract that `checkpoints.input_proof` names,
   at each start. It does not start on an input proof over another vault. Once running, it holds
   back any checkpoint that a proof of a missing event could strike, as
   [The cause is `inputs`](withdrawal-stalls.md#the-cause-is-inputs) describes.

8. **Record the parameter vote and the fault proof in the schedule's governance record,** through
   the timelock, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes, with these values:

   ```shell
   TARGET=$RECORD
   DATA=$(cast calldata 'setGovernanceContracts(address,address)' $VOTE $FAULT_PROOF)
   ```

   **Changes the live system.** The owner must approve this contract call, and the multisig signs
   the schedule and the execute. The record is set once and never changes, so check both addresses
   against the release's configuration first.

   The call reverts in these cases:

   - `UnauthorizedGovernance`, unless the timelock makes it;
   - `GovernanceContractsRecorded`, once the record is set;
   - `InvalidGovernanceContracts`, for a vote contract over another schedule, or a fault proof
     contract over another vault;
   - without a reason, for an address with no code.

   Once it executes, `cast call $RECORD 'vote()(address)' --rpc-url $RPC` prints `$VOTE`, and
   `cast call $RECORD 'faultProof()(address)' --rpc-url $RPC` prints `$FAULT_PROOF`.

   From then on, a trading server whose configuration names another vote or fault proof contract
   fails to start, with `governance_record_mismatch`. The start fails before the trading server
   records either contract in its log. A running one stalls its custody watcher before it mirrors
   anything from either.

9. **Deploy the registry lens** on Arbitrum, naming the registry. The lens is a read-only view over
   the registry and its staking contract, with no owner and no state of its own. The trading server
   reads it through `custody.evm.staking.registry.lens` to serve `GET /v1/operators`. It is last in
   the deployer's order, so that its address is the one that
   [Deploy the contracts](#deploy-the-contracts) planned.

   **Changes the live system.** The owner must approve the deployment.

   ```shell
   forge create src/RegistryLens.sol:RegistryLens --rpc-url $RPC --account <deployer> --broadcast --constructor-args $REGISTRY
   ```

   Set `LENS` to the address that the command prints, which must be the planned one, and check it:

   ```shell
   cast call $LENS 'registry()(address)' --rpc-url $RPC
   cast call $LENS 'staking()(address)' --rpc-url $RPC
   ```

   The first command prints `$REGISTRY`, and the second prints `custody.evm.staking.contract`.

**How to tell it is resolved.** All of these hold:

- the registry names the schedule;
- the schedule's governance record names the parameter vote and the fault proof;
- the vault names the input proof;
- the lens names the registry;
- every contract is at the address that the release's configuration names;
- every check above prints what it should;
- checks 2 to 5 in [Variables and checks](seed-relay.md#variables-and-checks) pass.

The relayer's checks there need a running trading server, so they wait for the first deployment.

## Deploy the bond escrow

Use this procedure for the launch vault only, in step 3 of
[Move to a new vault](vault-move.md#3-deploy-the-launch-contracts). The escrow holds the USDC bonds
that challenges of the vault's checkpoints post. It pays each dispute's winners from the bond that
the dispute forfeits.

The escrow accepts a bond only from a dispute contract that its vault names in
`isDisputeContract(address)`. The alpha's vault names none, so an escrow over it would accept
nothing.

**Changes the live system.** The owner must approve the deployment. The constructor values are in
[production-deployment.toml](production-deployment.toml).

The escrow has no owner, and nothing can change it once it is deployed. These are fixed:

- its token and its vault;
- each kind of dispute's base bond;
- the share of its bond that an inconclusive challenge forfeits;
- the most that its multiplier reaches;
- the time after which the multiplier halves.

Each kind's current bond is its base bond times a multiplier.

- A lost or inconclusive challenge sets the multiplier to twice the one that its bond was posted at,
  unless the current one is higher. It also restarts the halving period.
- The multiplier halves after each halving period with no lost or inconclusive challenge.
- The dispute contracts read the current bond from the escrow.

Run the command from `contracts/` in a checkout of the release's commit. `<deployer>` is the
keystore name of the account that deploys the launch contracts. The arguments are, in order:

1. `$USDC`, the USDC token that the launch vault holds;
2. `$VAULT`, the launch vault;
3. the `[bond_escrow]` values `availability_bond`, `price_bond` and `replay_bond`, in USDC base
   units;
4. `inconclusive_forfeit_bps`;
5. `max_multiple`;
6. `halving_period`, in seconds.

The vault may be deployed after the escrow, at its planned address. The escrow asks the vault about
each bond only when the bond is posted.

```shell
forge create src/BondEscrow.sol:BondEscrow --rpc-url $RPC --account <deployer> --broadcast --constructor-args $USDC $VAULT 5000000000 25000000000 25000000000 2000 8 2592000
```

The constructor reverts in these cases:

- `ZeroAddress`, when the token has no code or the vault is the zero address;
- `InvalidMaxMultiple`, for a cap that is not a power of two from 2 to 2^64;
- `InvalidBond`, for a base bond of zero, or one whose largest multiple would not fit;
- `InvalidForfeit`, for a share of zero or above 10,000 basis points;
- `InvalidHalvingPeriod`, for a period of zero.

Set `BOND_ESCROW` to the address that the command prints, which must be the planned one, and check
it:

```shell
cast call $BOND_ESCROW 'usdc()(address)' --rpc-url $RPC
cast call $BOND_ESCROW 'vault()(address)' --rpc-url $RPC
cast call $BOND_ESCROW 'bondOf(uint8)(uint256)' 0 --rpc-url $RPC
cast call $BOND_ESCROW 'bondOf(uint8)(uint256)' 1 --rpc-url $RPC
cast call $BOND_ESCROW 'bondOf(uint8)(uint256)' 2 --rpc-url $RPC
cast call $BOND_ESCROW 'inconclusiveForfeitBps()(uint256)' --rpc-url $RPC
cast call $BOND_ESCROW 'maxMultiple()(uint256)' --rpc-url $RPC
cast call $BOND_ESCROW 'halvingPeriod()(uint256)' --rpc-url $RPC
```

The commands print `$USDC`, `$VAULT`, the availability, price and replay bonds, the forfeit share,
the cap and the halving period of [production-deployment.toml](production-deployment.toml). **If the
token or the vault differs, deploy the escrow again.** Nothing refers to it until the launch vault's
dispute contracts do.

## Deploy the holds and availability challenges

Use this procedure for the launch vault only, in step 3 of
[Move to a new vault](vault-move.md#3-deploy-the-launch-contracts). Deploy the holds right after
the vault, before `LogHeads`, and the availability contract after the bond escrow.
`CheckpointHolds` records which of the vault's checkpoints its dispute contracts hold, and the vault
pays nothing against a held checkpoint or a later one.

`Availability` is the dispute contract through which anyone challenges a range of a checkpoint's
instructions they cannot get, and through which anyone answers by publishing the range on chain.

**Changes the live system.** The owner must approve each deployment. The constructor values are in
[production-deployment.toml](production-deployment.toml).

Neither contract has an owner, and nothing can change either once it is deployed. The vault names
the holds' address in its checkpoint store's terms, and the availability contract's address among
its dispute contracts. Both are planned before the vault deploys, so each must deploy at its
planned address.

Run the commands from `contracts/` in a checkout of the release's commit, with `<deployer>` the
keystore name of the account that deploys the launch contracts. Deploy the holds over the vault
first:

```shell
forge create src/CheckpointHolds.sol:CheckpointHolds --rpc-url $RPC --account <deployer> --broadcast --constructor-args $VAULT
```

The constructor reverts with `WrongStore`, naming the address the store names, unless the vault's
checkpoint store names this address as its holds. Set `HOLDS` to the address the command prints, and
check it:

```shell
STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
cast call $STORE 'holds()(address)' --rpc-url $RPC
cast call $HOLDS 'store()(address)' --rpc-url $RPC
```

The commands print `$HOLDS` and `$STORE`. Once the bond escrow is deployed, deploy the availability
contract. Its arguments are, in order: `$VAULT`; `$BOND_ESCROW`; the `[availability]` values
`deadline`, in seconds, and `gas_rate`, in USDC base units per byte; and the `[bond_burn]` share, in
basis points. The availability contract burns that share at once. The replay dispute game holds the
same share for the member's appeal.

```shell
forge create src/Availability.sol:Availability --rpc-url $RPC --account <deployer> --broadcast \
  --constructor-args $VAULT $BOND_ESCROW 7200 64 5000
```

The constructor reverts in these cases:

- `InvalidDeadline`, for a deadline under 60 seconds or over 604,800 (7 days);
- `InvalidBondBurn`, for a share of 0 or of 10,000 basis points or more;
- `WrongVault`, when the escrow names another vault or another token;
- `NoHolds`, when the vault's store names no holds.

Set `AVAILABILITY` to the address that the command prints, which must be the planned one, and check
it:

```shell
cast call $VAULT 'isDisputeContract(address)(bool)' $AVAILABILITY --rpc-url $RPC
cast call $AVAILABILITY 'holds()(address)' --rpc-url $RPC
cast call $AVAILABILITY 'escrow()(address)' --rpc-url $RPC
cast call $AVAILABILITY 'deadline()(uint64)' --rpc-url $RPC
cast call $AVAILABILITY 'gasRate()(uint256)' --rpc-url $RPC
cast call $AVAILABILITY 'bondBurnBps()(uint16)' --rpc-url $RPC
```

The commands print `true`, `$HOLDS`, `$BOND_ESCROW`, and the deadline, gas rate and share of
[production-deployment.toml](production-deployment.toml). **If either contract is at another
address, deploy the launch vault again.** The vault's terms and its list of dispute contracts are
fixed at deployment.

**If the availability contract prints another share, deploy the launch vault, and every contract
that names it, again as well.** The share is fixed for the contract's life, and nothing removes a
dispute contract once the vault names it. Each replay dispute game copies the availability
contract's share when it deploys. A wrong share here therefore also becomes the game's share.

The launch trading server answers challenges from a relayer of its own, `availability.relayer`,
which the checkpoint endpoint funds apart from the checkpoint and log-head relayers. Fund it before
the public opening, as
[Availability challenges](feed-and-custody-failures.md#availability-challenges) describes.

## Deploy the price vote

Use this procedure for the launch vault only, in step 3 of
[Move to a new vault](vault-move.md#3-deploy-the-launch-contracts), after the availability contract.

`PriceVote` is the dispute contract through which anyone challenges a logged venue price, and
through which MONKEY stakers decide the challenge by a vote. Its windows, quorum and slash are fixed
at deployment. The timelock may later set the rule that voters apply, within the bounds that the
deployment fixes.

**Changes the live system.** The owner must approve the deployment. The constructor values are in
`[price_vote]` of [production-deployment.toml](production-deployment.toml).

The vault names the price vote's address among its dispute contracts. The address is therefore
planned before the vault deploys, and the contract must deploy at it. Its arguments are, in order:

1. `$VAULT`;
2. `$BOND_ESCROW`;
3. the terms, `(commit,reveal,quorum_bps,slash_bps)`;
4. the bounds of the rule, `(min_window,max_window,max_tolerance_bps)`;
5. the first rule, `(window,[tolerance_bps])`, with the tolerances in the engine's asset class
   order;
6. the `[bond_burn]` share, in basis points.

Run the command from `contracts/` in a checkout of the release's commit:

```shell
forge create src/PriceVote.sol:PriceVote --rpc-url $RPC --account <deployer> --broadcast \
  --constructor-args $VAULT $BOND_ESCROW "(43200,43200,2000,1000)" "(1,300,500)" \
  "(30,[5,10,10,10,10,10,10,15])" 5000
```

The constructor reverts in these cases:

- `InvalidCommitPeriod` or `InvalidRevealPeriod`, for a window under 60 seconds or over 604,800
  (7 days);
- `InvalidQuorum`, for a quorum of 0 or over 10,000 basis points;
- `InvalidSlash`, for a slash under 100 or over 5,000 basis points;
- `InvalidBondBurn`, for a share of 0 or of 10,000 basis points or more;
- `InvalidWindowBounds`, `InvalidToleranceBound`, `InvalidWindow` or `InvalidTolerance`, for a rule
  or bounds outside the contract's limits;
- `WrongVault`, when the escrow names another vault or another token;
- `NoHolds`, when the vault's store names no holds.

Set `PRICE_VOTE` to the address that the command prints, which must be the planned one, and check
it:

```shell
cast call $VAULT 'isDisputeContract(address)(bool)' $PRICE_VOTE --rpc-url $RPC
cast call $PRICE_VOTE 'escrow()(address)' --rpc-url $RPC
cast call $PRICE_VOTE 'terms()((uint64,uint64,uint16,uint16))' --rpc-url $RPC
cast call $PRICE_VOTE 'rulesOf(uint256)((uint32,uint16[8]))' 1 --rpc-url $RPC
cast call $PRICE_VOTE 'bondBurnBps()(uint16)' --rpc-url $RPC
```

The commands print `true`, `$BOND_ESCROW`, and the terms, first rule and share of
[production-deployment.toml](production-deployment.toml). **If the contract is at another address,
deploy the launch vault again.** The vault's dispute contracts are set when it deploys. Only the
timelock can add one later, after its delay.

**If the contract prints another share, deploy the launch vault, and every contract that names it,
again as well.** The share is fixed for the contract's life, and nothing removes a dispute contract
once the vault names it.

Voters run `engine vote` beside `engine watch`, as [Run a watcher](watcher.md) describes. The
launch trading server needs no relayer for the vote. It only raises `price_challenged` while a
challenge holds its checkpoint.

## Deploy the appeal contract

Use this procedure for the launch vault only, in step 3 of
[Move to a new vault](vault-move.md#3-deploy-the-launch-contracts), after the price vote, which it
reads.

`BondAppeal` is the dispute contract through which a struck member appeals the share of its
self-bond that is due to be burned. The fault proof, the input proof, the price vote and the replay
dispute game each hold that share instead of burning it at once. The availability contract burns
its share at once, so its faults cannot be appealed.

MONKEY stakers decide each appeal by a vote on the price vote's terms, with stake at risk as in a
price vote. An upheld appeal returns the held share and the appeal's bond to the member. Any other
outcome burns the held share. The strike stands whatever the vote decides.

**Changes the live system.** The owner must approve the deployment. The appeal period is in
`[bond_appeal]` of [production-deployment.toml](production-deployment.toml).

Only a dispute contract that the vault lists can reserve stake and release a held share. The vault
therefore lists the appeal contract's address among its dispute contracts. The address is planned
before the vault deploys, and the contract must deploy at it. Its arguments are, in order:

1. `$VAULT`;
2. `$PRICE_VOTE`, whose escrow and vote terms the contract takes;
3. the appeal period, in seconds.

Run the command from `contracts/` in a checkout of the release's commit:

```shell
forge create src/BondAppeal.sol:BondAppeal --rpc-url $RPC --account <deployer> --broadcast \
  --constructor-args $VAULT $PRICE_VOTE 604800
```

The constructor reverts in these cases:

- `InvalidAppealPeriod`, for an appeal period under 86,400 seconds (a day) or over 2,592,000
  (30 days);
- `WrongVault`, when the price vote is over another vault.

Set `BOND_APPEAL` to the address that the command prints, which must be the planned one, and check
it:

```shell
cast call $VAULT 'isDisputeContract(address)(bool)' $BOND_APPEAL --rpc-url $RPC
cast call $BOND_APPEAL 'escrow()(address)' --rpc-url $RPC
cast call $BOND_APPEAL 'terms()((uint64,uint64,uint64,uint16,uint16))' --rpc-url $RPC
```

The commands print `true`, `$BOND_ESCROW`, and the terms. The terms are the `[bond_appeal]` period,
then the `[price_vote]` commit and reveal periods, quorum and slash, from
[production-deployment.toml](production-deployment.toml). At the file's values, the last command
prints `(604800 [6.048e5], 43200 [4.32e4], 43200 [4.32e4], 2000, 1000)`.

**If the contract is at another address, deploy the launch vault again.** The vault's dispute
contracts are set when it deploys. Only the timelock can add one later, after its delay.

No trading server or voter process reads the appeal contract. A member appeals, and stakers vote,
by calling it directly.

## Release the alpha vault's held shares

Use this procedure when the alpha's fault proof or input proof holds a share of a member's slashed
self-bond, and the owner decides that the member may appeal it. The vault that
[Deploy the contracts](#deploy-the-contracts) deploys names no appeal contract. Its fault proof and
input proof therefore keep each such share until the vault lists a `BondAppeal`. Until then, no
held share is returned or burned.

**Changes the live system.** The owner must approve each deployment and the timelock call.

Run the commands from `contracts/` in a checkout of the release's commit. `<deployer>` is the
keystore name of an account that holds ETH on Arbitrum.

1. **Check that the vault has a holds contract.** A `CheckpointHolds` contract records which of the
   vault's checkpoints a challenge holds, and the vault's checkpoint store returns its address from
   `holds()`. That address is fixed when the vault deploys. `BondAppeal` takes a price vote over the
   same vault, and a price vote's constructor reverts with `NoHolds` when the store has no holds
   contract:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   cast call $STORE 'holds()(address)' --rpc-url $RPC
   ```

   **If the command prints the zero address, no appeal contract can be deployed over this vault.**
   Its held shares are then never released. Stop here.

2. **Read when each share was held.** A member can appeal a share only within the appeal period,
   which counts from the hold. Set `FAULT_PROOF` and `INPUT_PROOF` to the vault's fault proof and
   input proof contracts, which [Deploy the contracts](#deploy-the-contracts) deployed. Then read
   each hold's time, the `heldAt` field, from both contracts:

   ```shell
   for c in "$FAULT_PROOF" "$INPUT_PROOF"; do
     [ -n "$c" ] || { echo "set FAULT_PROOF and INPUT_PROOF first"; break; }
     n=$(cast call "$c" 'holdCount()(uint256)' --rpc-url $RPC | cut -d' ' -f1)
     for ((id = 1; id <= n; id++)); do
       cast call "$c" 'holdOf(uint256)((address,uint64,bool,uint64,uint192))' $id --rpc-url $RPC
     done
   done
   ```

   Each line names the member, the time of the hold in seconds since the Unix epoch, whether the
   share is released, the signer epoch and the amount. Note the oldest unreleased hold that the
   member may appeal.

3. **Deploy a bond escrow over the vault.** The arguments are those of
   [Deploy the bond escrow](#deploy-the-bond-escrow), with this vault's token:

   ```shell
   USDC=$(cast call $VAULT 'usdc()(address)' --rpc-url $RPC)
   forge create src/BondEscrow.sol:BondEscrow --rpc-url $RPC --account <deployer> --broadcast \
     --constructor-args $USDC $VAULT 5000000000 25000000000 25000000000 2000 8 2592000
   ```

   Set `BOND_ESCROW` to the address that the command prints. The escrow needs no timelock call.

4. **Deploy a price vote over the vault and the escrow.** The arguments are those of
   [Deploy the price vote](#deploy-the-price-vote):

   ```shell
   forge create src/PriceVote.sol:PriceVote --rpc-url $RPC --account <deployer> --broadcast \
     --constructor-args $VAULT $BOND_ESCROW "(43200,43200,2000,1000)" "(1,300,500)" \
     "(30,[5,10,10,10,10,10,10,15])" 5000
   ```

   Set `PRICE_VOTE` to the address that the command prints. The appeal contract reads the price
   vote's escrow and terms once, when it deploys.

   **Do not add the price vote to the vault's dispute contracts.** A listed price vote accepts
   challenges of this vault's logged prices, and this vault's trading server watches for none. A
   challenge would hold the vault's checkpoints for its vote. An upheld challenge would strike the
   signer's epoch.

5. **Choose the appeal period, and deploy the appeal contract.** The appeal contract fixes the
   period when it deploys, from 86,400 seconds (a day) to 2,592,000 seconds (30 days). The period
   counts from each hold's time. For the noted hold, it must end well after the timelock call of
   step 6 executes, which is 3 days after the call is scheduled.

   **A hold older than about 27 days when the call is scheduled cannot be appealed through any
   appeal contract.** Set `PERIOD` to the period in seconds. Use the `[bond_appeal]` value of
   604,800 seconds, which is 7 days, if the noted hold's period then ends well after the call
   executes. Otherwise, choose a longer period:

   ```shell
   forge create src/BondAppeal.sol:BondAppeal --rpc-url $RPC --account <deployer> --broadcast \
     --constructor-args $VAULT $PRICE_VOTE $PERIOD
   ```

   Set `BOND_APPEAL` to the address that the command prints, and check it:

   ```shell
   cast call $BOND_APPEAL 'escrow()(address)' --rpc-url $RPC
   cast call $BOND_APPEAL 'terms()((uint64,uint64,uint64,uint16,uint16))' --rpc-url $RPC
   ```

   The commands print `$BOND_ESCROW`, then the terms: `$PERIOD` and the price vote's commit and
   reveal periods, quorum and slash. At the `[bond_appeal]` period, the last command prints
   `(604800 [6.048e5], 43200 [4.32e4], 43200 [4.32e4], 2000, 1000)`.

6. **Add the appeal contract to the vault's dispute contracts.** Set `NEW_DISPUTE` to
   `$BOND_APPEAL`, and follow the end of step 6 of
   [Deploy the rotation contracts](#deploy-the-rotation-contracts). The call executes after the
   timelock's delay of 259,200 seconds, which is 3 days.

   **The member cannot appeal until the call has executed.** Until the vault lists the appeal
   contract, an appeal reverts with `NotDisputeContract`, and the member keeps the bond. The member
   appeals once the call has executed, within the period.

**How to tell it is resolved:** once the call executes, this command prints `true`:

```shell
cast call $VAULT 'isDisputeContract(address)(bool)' $BOND_APPEAL --rpc-url $RPC
```

The member then appeals within the period and posts the escrow's price bond, 25,000 USDC, as
[A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes. MONKEY stakers
vote as [Appeals](watcher.md#appeals) describes, and anyone resolves the appeal once its vote ends.
Once the period has passed, anyone can call `burnUnappealed` to burn a share that no one appealed.
No appeal can then return it.

Stakers can vote on an appeal only while the operator registry follows this vault. After the move
to the launch vault, the registry follows the launch vault, so every appeal of this vault's shares
must be resolved before the move.

## Deploy the replay dispute game

Use this procedure for the launch vault only, in step 3 of
[Move to a new vault](vault-move.md#3-deploy-the-launch-contracts), after the appeal contract.

The replay dispute game settles a challenge of a checkpoint whose state root the published
instructions do not produce. The challenger and each defender narrow the instructions down to one
step of one instruction. A zero-knowledge proof of that step then decides the game.

Three contracts make up the game. `ReplayDispute` takes the challenges and the moves, and
`ReplayDisputeExtension` runs its rarer calls. `ReplayDisputeTakeOver` hands a reserved defence on
to another defender, and runs each call that the extension does not know.

`ReplayDispute` deploys two more contracts itself. `ReplayInit` computes where a disputed
instruction's steps start, and `ReplayProofs` opens and decides the verification sessions of the
proofs.

**The game is deployed unnamed.** The vault does not name it among its dispute contracts, so the
game can take no bond, hold no checkpoint and strike nothing.
[Name the replay dispute game](#name-the-replay-dispute-game) names it once a proof can decide its
games.

**Changes the live system.** The owner must approve each deployment. The proposed constructor
values are in `[replay_dispute]` of [production-deployment.toml](production-deployment.toml).

None of the three contracts has an owner. These are fixed at deployment:

- the vault, the bond escrow and the availability contract;
- the state root of an empty engine, from which a log's first checkpoint is disputed;
- the time for each move, the window for a proof and the time for a verification session;
- the most that a side's list of a step's reads may weigh.

Only the vault's timelock can change the game. It names the verifier of the proofs, and the record
of each release's guest program, whose proof decides a game's last step. It may also raise the
horizon, which is the number of rounds of 16 in which a game narrows one instruction's steps.

Each challenge and each open defence posts the replay bond that the bond escrow currently sets. The
bond is 25,000 USDC at launch, and at most 200,000 USDC. The reserved defence posts no bond.

Run the commands from `contracts/` in a checkout of the release's commit. `<deployer>` is the
keystore name of the account that deploys the launch contracts.

Deploy the take-over extension first. Its arguments are, in order:

1. `$VAULT`, `$BOND_ESCROW` and `$AVAILABILITY`;
2. `genesis_root`, the state root of an empty engine;
3. `move_time`, `proof_window` and `session_time`, in seconds, as one list;
4. `max_list_weight`.

```shell
forge create src/ReplayDisputeTakeOver.sol:ReplayDisputeTakeOver --rpc-url $RPC --account <deployer> --broadcast --constructor-args $VAULT $BOND_ESCROW $AVAILABILITY 0x3015cc2d99d74b48829b4113878a737afc27da09f8f68c134672bd184b3ae31a "[1800,21600,3600]" 150
```

Set `REPLAY_TAKE_OVER` to the address that the command prints. Then deploy the extension. It takes
the take-over extension's arguments, with `$REPLAY_TAKE_OVER` after `$AVAILABILITY`:

```shell
forge create src/ReplayDisputeExtension.sol:ReplayDisputeExtension --rpc-url $RPC --account <deployer> --broadcast --constructor-args $VAULT $BOND_ESCROW $AVAILABILITY $REPLAY_TAKE_OVER 0x3015cc2d99d74b48829b4113878a737afc27da09f8f68c134672bd184b3ae31a "[1800,21600,3600]" 150
```

Set `REPLAY_EXTENSION` to the address that the command prints. Then deploy the game. It takes the
take-over extension's arguments, with `$REPLAY_EXTENSION` after `$AVAILABILITY`, and
`horizon_levels` last:

```shell
forge create src/ReplayDispute.sol:ReplayDispute --rpc-url $RPC --account <deployer> --broadcast --constructor-args $VAULT $BOND_ESCROW $AVAILABILITY $REPLAY_EXTENSION 0x3015cc2d99d74b48829b4113878a737afc27da09f8f68c134672bd184b3ae31a "[1800,21600,3600]" 150 8
```

Each constructor reverts in these cases:

- `InvalidTerms`, for a move time or a session time under 60 seconds or over 86,400 (1 day);
- `InvalidTerms` too, for a proof window under 60 seconds or over 604,800 (7 days), or a list
  weight of 0;
- `WrongVault`, when the escrow or the availability contract names another vault, or the escrow
  names another token;
- `WrongVault` too, when the vault's checkpoint store names no holds.

The extension's constructor also reverts with `WrongExtension`, for a take-over extension deployed
with other arguments than the extension's. The game's constructor also reverts in these cases:

- `InvalidHorizon`, for a horizon of 0 or over 15;
- `WrongExtension`, for an extension deployed with other arguments than the game's.

Set `REPLAY_DISPUTE` to the address that the command prints, and check it:

```shell
cast call $REPLAY_DISPUTE 'extension()(address)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'takeOverExtension()(address)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'escrow()(address)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'availability()(address)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'genesisRoot()(bytes32)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'moveTime()(uint64)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'proofWindow()(uint64)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'sessionTime()(uint64)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'maxListWeight()(uint64)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'horizonLevels()(uint8)' --rpc-url $RPC
cast call $REPLAY_DISPUTE 'bondBurnBps()(uint16)' --rpc-url $RPC
cast call $VAULT 'isDisputeContract(address)(bool)' $REPLAY_DISPUTE --rpc-url $RPC
```

The commands print `$REPLAY_EXTENSION`, `$REPLAY_TAKE_OVER`, `$BOND_ESCROW` and `$AVAILABILITY`.
They then print the genesis root, the three times, the list weight, the horizon and the share of
[production-deployment.toml](production-deployment.toml), then `false`.

**If the game prints another availability contract than `$AVAILABILITY`, deploy the take-over
extension, the extension and the game again over `$AVAILABILITY`.** The game copies its share
from the availability contract that it names, so a game deployed again over `$AVAILABILITY` prints
that contract's share.

**If the game prints `$AVAILABILITY` and another share, act as
[Deploy the holds and availability challenges](#deploy-the-holds-and-availability-challenges) says
for an availability contract with another share.** A game deployed again would copy the same share.

**If anything else differs, deploy the take-over extension, the extension and the game again.**
Nothing refers to any of them until the timelock names the game.

## Name the replay dispute game

Use this procedure once, when all of these hold:

- the record of each release's guest program is deployed, and holds the guest program of the
  release that the vault names. That record is the registry's, once the registry deploys one;
- the step verifier, the contract that verifies the zero-knowledge proof of a step, is deployed;
- a prover of the release's guest program runs for the trading server's defences and for the
  watchers. A watcher proves with `[dispute.prover]`, on its own machine or on a cloud instance, as
  [Replay disputes](watcher.md#replay-disputes) describes. The trading server's enclave image holds
  no prover, so the trading server proves on a cloud instance, with `backend = "cloud"`.

Until then, leave the game unnamed. A game named before all three hold would take challenges that
no proof can decide. Each challenge would hold payments against its checkpoint, and every later one,
until it ended inconclusive.

Set `PROGRAMS` to the record's address and `STEP_VERIFIER` to the step verifier's, and check the
first two conditions:

```shell
cast call $PROGRAMS 'programOf(bytes32)(bytes32)' $(cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC) --rpc-url $RPC
cast code $STEP_VERIFIER --rpc-url $RPC
```

The first command prints a program hash that is not zero. The second prints the verifier's code,
not `0x`. Check both addresses against their deployments too, because the game accepts any address
as its verifier and as its record.

Start the defenders before the timelock names the game. Once the vault names it, anyone can
challenge a checkpoint. A challenge that no defence answers within one move's time strikes the
checkpoint, and takes the self-bond of the member that the checkpoint names. Until then, the
trading server and the watcher read the game's terms and find no challenge.

1. Add `[replay_dispute]` to the trading server's configuration, so that it defends its own
   checkpoints. A changed configuration is a new release, so ship it as
   [Upgrade to a new release](#upgrade-to-a-new-release) describes.

   ```toml
   [replay_dispute]
   contract = "0x..."         # $REPLAY_DISPUTE
   relayer = "0x..."          # the defending relayer that the checkpoint endpoint funds
   poll_interval = "5s"       # how often the trading server reads the game; 5 s when left out
   ```

   The trading server reads the game every `poll_interval`. While it holds the turn, for each
   challenge of a checkpoint that its key signed, it opens the challenge's reserved defence, the one
   slot that the checkpoint's signing key authorises. Its current key also authorises the slot for
   a checkpoint of an epoch that has ended, as after a promotion. Its key signs only the digest that
   its configuration gives for the game, the challenge and the relayer.

   Only the relayer can move the defence. The trading server therefore plays it from its own log for
   as long as its process runs, also after it hands the turn to the next member. When another
   member's relayer holds the reserved defence, the trading server leaves it to that member. When a
   challenger asks for an instruction that the defence opened with, the trading server's
   `[availability]` section publishes it.

   If the member whose relayer holds the defence stops, the defence's moves go unmade. A move may
   then wait half a move's time, 15 minutes at launch. The trading server that holds the key then
   computes the move and takes the defence over. Its key signs the hand-over to its own relayer, and
   it plays the defence from then on.

   The trading server stops if the game asks for instructions on another Availability contract than
   the one `[availability] contract` names.

   - **Times.** A defence and its first move must both land within one move's time of the
     challenge, 30 minutes at launch. Each later move has 30 minutes from the move before it, and a
     side that misses its move loses its game.
   - **The relayer.** The reserved defence posts no bond. The relayer pays each defence's gas,
     through the checkpoint endpoint, so fund it with ether alone, however many challenges of its
     checkpoints come at once.
   - **Other senders.** The relayer must differ from the checkpoint, log-head, seed relay and
     availability relayers, and from the liveness caller. A configuration that reuses one of them
     does not load, nor does one without `[checkpoints]`, `[log_heads]` and `[availability]`.
   - **The prover.** `[replay_dispute.prover]` sets the release's prover, which proves the last step
     of each game the trading server defends. It accepts the same fields as the watcher's
     `[dispute.prover]`. The enclave image holds no `engine-guest`, so a `local` backend proves
     nothing there. Use `backend = "cloud"`, as
     [Proving on a cloud instance](watcher.md#proving-on-a-cloud-instance) describes.
   - **The cloud prover's key.** The trading server accepts its service account key only as a
     delivered secret, `credentials = { secret = "…" }`. The secret holds the key's JSON in base64,
     since a secret's value holds no spaces. A production build rejects a key from a file, since the
     host controls the trading server's files.
   - **Without the key.** The trading server runs without the secret, and `secret_missing` pages.
     Its prover then proves nothing. A secret that holds no usable key pages
     `prover_key_unusable`.
   - **The cloud prover's prefix.** Give each trading server and each watcher that shares a project
     a `name_prefix` of its own. Each of them deletes every instance with its prefix that none of
     its current proofs uses.
   - **Without a prover.** A game of the trading server's that reaches its proof is then decided by
     the challenger's proof, or ends inconclusive.
   - **Failures.** The trading server pages `replay_defence_failed` when it cannot open or take
     over the reserved defence. It pages `replay_move_failed` when a move fails: the chain refuses
     it twice in a row, it cannot be computed for a quarter of a move's time, or its time passes.
   - **A late proof.** The trading server also pages `replay_move_failed` when its proof of a game's
     last step cannot finish in time.
   - **A lost game.** The trading server pages `replay_defence_lost` once for each game that ends
     against its defence. A start also pages it for a game that ended while the trading server was
     down, within a week of its challenge.
   - **Payment.** A reserved defence that wins is paid the challenger's forfeited bond, less the
     escrow's inconclusive share, which goes to the vault as house capital. It posted no bond, so
     the game owes it nothing back. The bond escrow credits the payment to the relayer, and anyone
     pays it out with `claim(<relayer>)` on the bond escrow.

   The trading server raises `replay_challenged` for each open challenge of its checkpoints while
   it holds the turn.

   The key moves with each turn, so the member that a checkpoint identifies may no longer hold it.
   That member can defend its checkpoint by hand, as
   [Take over a reserved defence by hand](#take-over-a-reserved-defence-by-hand) describes.

2. Add `[dispute]` to the configuration of the operator's watcher, `engine watch`, so that it
   challenges a false checkpoint itself. [Replay disputes](watcher.md#replay-disputes) says what the
   watcher does with it.

   ```toml
   [dispute]
   contract = "0x..."                             # $REPLAY_DISPUTE
   key_file = "/etc/engine-watch/dispute.key"     # the account's private key in hex
   defend = false                                 # true also defends checkpoints that the copy reaches
   ```

   The watcher challenges each checkpoint that `watch_root_mismatch` names, inside the checkpoint's
   challenge window, once its copy reaches the checkpoint's parent. Its challenge names the state
   root and the command prefix that its copy reaches at that sequence number. It then raises
   `watch_replay_challenged`, and plays the game from its copy.

   - **`defend`.** With `defend = true`, the watcher also defends each challenge of a checkpoint
     whose root and command prefix its copy reaches. It takes one of the three open slots, while at
     least half of the first move's time is left. It publishes the instruction that its defence
     opened with when the challenger asks for it.
   - **The prover.** With `[dispute.prover]`, the watcher proves the last step of each game it plays,
     on its own machine. [Replay disputes](watcher.md#replay-disputes) says what the machine needs.
   - **The no-proof cost.** A defence whose game ends with no proof forfeits a fifth of its bond, as
     the challenger does. A watcher without a prover pays it for every game that no one else proves.
   - **The account.** Each challenge and each defence posts the replay bond from the account, at
     most 200,000 USDC. A request for a game's instruction deposits the availability bond from it
     too, at most 40,000 USDC. Fund it with ether for gas, and with 240,000 USDC for each game that
     it may play at once.
   - **Other senders.** Two senders at one account take each other's nonces. Use an account apart
     from the `[prove]` and `[availability.challenger]` accounts: the watcher refuses to start when
     two of its sections name one account. Use one apart from the staker's account that
     `engine vote` sends from too: the voter refuses to start when its account is one that the
     watcher sends from. Keep the key file readable by the watcher alone.
   - **Payment.** The bond escrow and the game each credit what they pay the account. Anyone pays a
     credit out with `claim(<account>)` on the contract that holds it.

3. Check that the trading server and the watcher run with their sections, and that their accounts
   hold their funds:

   ```shell
   USDC=$(cast call $VAULT 'usdc()(address)' --rpc-url $RPC)
   cast balance <relayer> --rpc-url $RPC
   cast balance <account> --rpc-url $RPC
   cast call $USDC 'balanceOf(address)(uint256)' <account> --rpc-url $RPC
   ```

   `<relayer>` is the trading server's `[replay_dispute]` relayer and `<account>` the address of the
   watcher's `[dispute]` key. Each prints ether for gas, and the account at least the USDC that its
   step names.
   The trading server's log shows no `reading the replay dispute game's terms` warning. **If either
   is not running or not funded, do not run the batch.**

4. Through the timelock, run one batch with three calls. The first names the game among the vault's
   dispute contracts. The other two name the step verifier and the record on the game's proofs
   contract. Follow
   [Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch)
   with these values:

   ```shell
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   PROOFS=$(cast call $REPLAY_DISPUTE 'proofs()(address)' --rpc-url $RPC)
   TARGETS="[$STORE,$PROOFS,$PROOFS]"
   VALUES="[0,0,0]"
   PAYLOADS="[$(cast calldata 'addDisputeContract(address)' $REPLAY_DISPUTE),$(cast calldata 'setVerifier(address)' $STEP_VERIFIER),$(cast calldata 'setPrograms(address)' $PROGRAMS)]"
   ```

   **Changes the live system.** The owner must approve this batch, and the multisig signs the
   schedule and the execute. The batch reverts in these cases:

   - `NotGovernance`, for a call that the timelock does not make;
   - `NoCode`, for a game address with no code;
   - `AlreadyDisputeContract`, once the vault names the game.

   Once it executes, these commands print `true`, `$STEP_VERIFIER` and `$PROGRAMS`:

   ```shell
   cast call $VAULT 'isDisputeContract(address)(bool)' $REPLAY_DISPUTE --rpc-url $RPC
   cast call $PROOFS 'verifier()(address)' --rpc-url $RPC
   cast call $PROOFS 'programs()(address)' --rpc-url $RPC
   ```

   From then on, anyone can challenge a checkpoint inside its challenge window. The challenge holds
   the checkpoint, and every later one, until it resolves. If the challenger wins every game, the
   game strikes the checkpoint's signer epoch, and the member that the checkpoint names loses its
   self-bond.

**How to tell it is resolved.** The vault names the game, and the game's proofs contract names the
step verifier and the record. The trading server and the watcher run with their sections.

## Take over a reserved defence by hand

Use this when a challenge of a checkpoint from your member's turn has a reserved defence that no one
plays, and your member no longer holds the signing key. The member that holds the key may have
stopped, or may not defend the checkpoint. A strike would then slash your member's self-bond.

Your trading server pages nothing in this case. Watch the game's challenges of your turn's
checkpoints while they are in their challenge window. The holder's trading server pages
`replay_defence_failed` or `replay_move_failed`.

Your member's admin key pair can then defend the checkpoint in one of two ways:

- open the reserved defence while its slot is still empty, once half the first move's time has
  passed;
- take the defence over from a defender that has left a move unmade for half the move's time.

The registry records the admin key pair only while your member is registered. Stay registered until
the checkpoints of your last turn have left their challenge window.

1. Read the challenge and its reserved game. The reserved defence of challenge `<id>` is game
   `<id>` times four:

   ```shell
   CHALLENGE_TYPE='(address,uint64,uint8,uint8,uint8,bool,uint64,uint64,uint64,uint64,uint16,uint64,bytes32,bytes32,bytes32,uint256,(bytes32,bytes32),(bytes32,bytes32))'
   GAME_TYPE='(address,uint8,uint8,bool,bool,bool,bool,bool,bool,bool,uint64,uint64,uint64,uint64,uint64,uint64,uint64,uint64,uint32,bytes32,(bytes32,bytes32),(bytes32,bytes32),(bytes32,bytes32),bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,uint256,uint256,address,uint256)'
   cast call $REPLAY_DISPUTE "challengeOf(uint256)($CHALLENGE_TYPE)" <id> --rpc-url $RPC
   cast call $REPLAY_DISPUTE "gameAt(uint256)($GAME_TYPE)" <game> --rpc-url $RPC
   cast call $REPLAY_DISPUTE 'takenOverAt(uint256)(uint64)' <game> --rpc-url $RPC
   ```

   The first command prints the challenge as one tuple. Its third field is its status, `1` while it
   is open, and its eighth is the time it opened, in Unix seconds. The second command prints the
   game as one tuple:

   - the first field is the defender, the zero address for an empty slot;
   - the second is the stage: `1` for the claims between instructions, `2` for the opening, `3` for
     the claims inside the instruction, `4` for the lists;
   - the fourth is `true` while the challenger is to move;
   - the ninth is `true` once the defender has posted its list;
   - the thirteenth is the move's due time, in Unix seconds.

   The third command prints the due time of the move in which the defence last changed hands, or
   `0` if it never has.

   Go on only in one of these two cases. The challenge's status must be `1` in both.

   - **An empty slot.** The defender is the zero address, at least 15 minutes have passed since the
     challenge opened, and fewer than 30. The third command's output then plays no part.
   - **A stalled defender.** The defender owes the move: the stage is `1`, `2` or `3` with the fourth
     field `false`, or the stage is `4` with the ninth field `false`. The fifth field is `false`, as
     `true` means a publication has paused the game. The due time is less than 15 minutes away and
     has not passed. The third command's output is not that due time, which would mean the move has
     changed hands once already.

2. Sign the hand-over offline with the member's admin key pair, as
   [Operator candidates](operator-candidate.md) describes for a registration. Name the member's
   relayer as the new defender:

   ```shell
   engine admin --config <member's config> --ledger --pq-key-file <admin ML-DSA-65 key file> \
     sign-take-over --game <game> --last-hand-over <the third command's output> \
     --from <the game's defender> --to <member's relayer>
   ```

   The command prints the digest, the admin key, both signatures and the game.

3. Send the hand-over from any account you hold, signed as
   [Tools on the administrative workstation](reference.md#tools-on-the-administrative-workstation)
   describes:

   ```shell
   cast send $REPLAY_DISPUTE 'takeOver(uint256,address,bytes,bytes)' <game> <member's relayer> \
     <signature> <pqSignature> --account <account> --rpc-url $RPC
   ```

   The transaction reverts in these cases:

   - `NotStalled`, when the defender has not stalled yet, a publication has paused the game, the
     move's due time has passed, or the move has already changed hands;
   - `NotAuthorized`, when the pair is not your member's, as the registry records it;
   - `DefencesClosed`, for an empty slot once the first move's time has passed;
   - `WrongStage`, once the game has ended.

**How to tell it is resolved.** Step 1's second command prints your member's relayer as the defender,
in the tuple's first field.
Your member's trading server then plays the defence from its log, as it plays any defence its
relayer holds, and the next move lands before its due time.

## Move the registry to the first release

Use this procedure once, after [Prepare a release](#prepare-a-release) has built the first release,
and before [First deployment](#first-deployment) names it on the vault.

The registry deployed with the placeholder release of step 5 in
[Deploy the contracts](#deploy-the-contracts). Before the timelock turns rotation on, the registry's
operator release must be the first release's, the one that the vault names.

**Changes the live system.** The owner must approve the timelock call.

The timelock installs the first release on the initial operator with `installOperator`.

The other way is to register the operator as a candidate, and move its candidacy with `setRelease`.
That needs a self-bond. `register` locks the candidate's staked MONKEY, which nobody holds before
the first release emits it, unless the registry's minimum self-bond is zero, as staging's is. Use
`installOperator` for production.

1. Take the first release's values from its manifest, as step 1 of
   [First deployment](#first-deployment) does, and set them:

   ```shell
   DIGEST=0x...                                   # measurement.json: launch_digest (48 bytes)
   CONFIG_HASH=0x$(sha256sum node.toml | cut -d' ' -f1)
   ADMIN_KEY=0x...                                # the address of operator.public_key
   ADMIN_PQ_KEY_ID=0x...                          # the id of operator.pq_public_key: jq -r .key_id <its file>
   ```

   Confirm that the release belongs to no other candidate, which makes the call revert
   `ReleaseTaken`:

   ```shell
   cast call $REGISTRY 'releaseOwner(bytes32)(address)' $(cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)) --rpc-url $RPC
   ```

   The command prints the zero address.

2. Through the timelock, call `installOperator` on the registry, as
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   describes. Give the admin key's own address as the candidate, since that is the initial
   operator's candidate identity:

   ```shell
   TARGET=$REGISTRY
   DATA=$(cast calldata 'installOperator(address,address,bytes32,bytes,bytes32)' $ADMIN_KEY $ADMIN_KEY $ADMIN_PQ_KEY_ID $DIGEST $CONFIG_HASH)
   ```

   **Changes the live system.** The owner must approve this contract call, and the multisig signs
   the schedule and the execute. Batch it with the call in
   [Record the release's guest](#record-the-releases-guest).

   The call reverts in these cases:

   - `UnauthorizedGovernance`, unless the timelock makes it;
   - `RotationActive`, while rotation is on;
   - `TurnsPending`, while a drawn turn of the registry's schedule runs;
   - `InvalidLaunchDigest`, unless the digest is 48 bytes;
   - `ZeroAddress`, for a zero candidate or key;
   - `NoPqKey`, for a zero PQ key id;
   - `ReleaseTaken`, for a release that another candidate owns.

   The call keeps the initial operator's key pair. The engine mirrors an installation as a rotation
   only when it names another pair than the current one.

3. Confirm the registry's release:

   ```shell
   cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC
   cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)
   ```

   The third field of the first command's output is `$ADMIN_PQ_KEY_ID`, and its fourth equals the
   second command's output.

   Once step 1 of [First deployment](#first-deployment) has named the release on the vault, the
   fourth field also equals the vault's `currentRelease()`. Every `setRotation(true)` requires the
   registry's release to equal the vault's, as
   [Register the incumbent before rotation is turned on](operator-candidate.md#register-the-incumbent-before-rotation-is-turned-on)
   describes.

The call waits out the timelock's delay like any other. To spend one delay instead of two, schedule
it in one batch with step 1 of [First deployment](#first-deployment), as
[Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch)
describes.

**How to tell it is resolved.** The registry's operator release is the first release's. If the
first release changes before First deployment, call `installOperator` again with the new values.

## First deployment

Use this procedure to bring up the first release on a new vault.

Before step 1, complete and check each of the following:

- The contracts are deployed and wired as [Deploy the contracts](#deploy-the-contracts) and
  [Deploy the rotation contracts](#deploy-the-rotation-contracts) describe, with the vault's signing
  key still a placeholder.
- The registry names the first release, as
  [Move the registry to the first release](#move-the-registry-to-the-first-release) describes.
- Check the values against the chain, where `$STAKING` is `custody.evm.staking.contract`:

  ```shell
  cast call $VAULT 'exitPeriod()(uint64)' --rpc-url $RPC
  cast call $VAULT 'claimWindow()(uint64)' --rpc-url $RPC
  cast call $VAULT 'staleAfter()(uint64)' --rpc-url $RPC
  cast call $TIMELOCK 'getMinDelay()(uint256)' --rpc-url $RPC
  cast call $MINTER 'vault()(address)' --rpc-url $RPC
  cast call $STAKING 'epoch()(uint256)' --rpc-url $RPC
  cast call $STAKING 'cooldown()(uint256)' --rpc-url $RPC
  cast call $INPUT_PROOF 'allowedLag()(uint64)' --rpc-url $RPC
  ```

  Each value equals the one in [production-deployment.toml](production-deployment.toml), and the
  minter's vault is `$VAULT`.
- The host is a bare-metal AMD SEV-SNP machine.
- DNS for the API domain and a CAA record are in place, as
  [Before the first certificate](certificate-renewal-failure.md#before-the-first-certificate)
  describes.
- A receiver for Critical alerts is running.
- The [companion processes](#companion-processes) are planned.

1. **Name the release.** The timelock calls `setCurrentRelease(launch_digest, config_hash)` on the
   vault, following
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   with these values:

   ```shell
   DIGEST=0x...                                   # measurement.json: launch_digest (48 bytes)
   CONFIG_HASH=0x$(sha256sum node.toml | cut -d' ' -f1)
   TARGET=$VAULT
   DATA=$(cast calldata 'setCurrentRelease(bytes,bytes32)' $DIGEST $CONFIG_HASH)
   ```

   **Changes the live system.** The owner must approve this contract call, and then the multisig
   signs the schedule and the execute. Batch it with the call in
   [Record the release's guest](#record-the-releases-guest).

   Confirm the release that the vault names:

   ```shell
   cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
   cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)
   cast call $VAULT 'releaseGeneration()(uint64)' --rpc-url $RPC
   ```

   The first two commands print the same hash, which is also the third field of the registry's
   `operatorInEffect()`, and the generation has risen by one. Wait until the
   block holding the execute is `finalized`, about 15 minutes after its batch is posted, as
   [Chain finality](reference.md#chain-finality) describes. The trading server reads the release at
   that block.

2. **Boot with new keys.**
   - **Make the log disk.** It is a second disk, on the host's other NVMe drive than the data
     disk's, which the image mounts at `/data/log`, as
     [the production template](production-node.toml) says. A production build rejects a
     configuration whose log directory shares a device with the history index, the recovery caches
     or the daily snapshots.
   - **Make the data disk,** with `config.toml`, which is the file that you hashed, renamed, and an
     empty file named `new-key`.
   - **Start the VM** on the host with the launch flags in `measurement.json`, as
     [Boot on an SEV-SNP host](../../image/README.md#boot-on-an-sev-snp-host) describes. Forward
     `tee.sealing.secrets.listen` from the operator's addresses.

   **Changes the live system.** The owner must approve the deployment of this image and
   configuration.

   The trading server then holds, raising `secret_missing` for each secret, with only its delivery
   listener up. It continues once it has the chain access that the secrets give it.

3. **Deliver the secrets,** as [Secrets](key-recovery.md#secrets) describes.

   **Changes the live system.** The owner must approve the delivery.

   The delivery tool prints `sealed: version 1`. Then `curl -sk $API/v1/attestation` answers, while
   `/v1/markets` does not. The serial console shows `signer_unregistered`, which is expected because
   the vault does not yet name this key. If the console shows `secrets_start_failed` instead, a
   provider rejected a delivered key. See [Alerts](alerts.md).

4. **Verify the attestation** against `release.toml`, or in staging against `release-staging.toml`,
   and take `$SIGNER` and `$PIN` from it, as
   [The trading server's attested key and its pin](reference.md#the-trading-servers-attested-key-and-its-pin)
   describes.

   `verify-attestation` exits 0, and prints
   `verified: release <name>, enclave 0x… and ML-DSA key 0x…, encryption key 0x…, config production.toml`.
   In staging, it identifies the member's file, such as `config staging.toml`. The configuration
   that it identifies is the `[config_hashes]` entry whose hash is `$CONFIG_HASH`.

5. **Register the signing key.** Deploy the enclave's ML-DSA key blob, check it, and have the
   timelock call `setSigner($SIGNER, $PQ_KEY_ID)`, as
   [Install a signer's ML-DSA key](reference.md#install-a-signers-ml-dsa-key) describes.

   **Changes the live system.** The owner must approve the blob's deployment and this contract call,
   and the multisig signs it. `setSigner` raises `signerEpoch`.

   Confirm the signing key pair:

   ```shell
   cast call $VAULT 'checkpointSigner()(address)' --rpc-url $RPC
   cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC
   ```

   The commands print `$SIGNER` and `$PQ_KEY_ID`. Once the block is `finalized`, the trading server
   starts by itself. It reads the vault every `checkpoints.retry_interval`, so `signer_unregistered`
   resolves within seconds of finality, and `/v1/markets` answers once the trading server has
   recovered its log.

6. **Let the first start finish.** On its first trusted time sample from the Roughtime servers, the
   trading server activates the newest protocol version and sequences
   `config/production-genesis.toml` as administrative instructions. Confirm both:

   ```shell
   curl -sf $API/v1/markets | jq length
   curl -sf $API/v1/house/state | jq .seq
   ```

   The first command prints the number of launch markets, and the second prints a number that rises
   between runs. **A `genesis_refused` or `protocol_activation_failed` page means that the
   configuration's genesis does not apply to the log. Do not edit the log. Fix the configuration and
   make a new release.**

   The release configurations name the input proof in `[checkpoints] input_proof`. With it named,
   the trading server signs no checkpoint until both of these hold:

   - Step 9 has recorded the staking configuration, and the trading server has then recorded how
     many events each contract it mirrors has emitted.
   - The custody watcher's scan of the staking contract has reached blocks less than 11 hours and 50
     minutes old. That age is the input proof's allowed lag, a proposed 12 hours, less 10 minutes.

   Until both hold, `latestSeq()` does not move, and after 30 minutes the Warning
   `checkpoint_withheld` fires with cause `inputs`. The page is expected, and it resolves with the
   first checkpoint.

   **Finish steps 8 and 9 well within 14 days of the vault's deployment.** The vault's exit period
   is 14 days. Once the vault has gone that long without a checkpoint, anyone can start its
   permanent exit, which ends checkpoints, deposits and signed withdrawals on it for good.

7. **Check the certificate.** `curl -sf $API/v1/health` succeeds without `-k`, and the following
   command prints `0`:

   ```shell
   curl -s http://<metrics host>:9464/metrics | grep engine_tls_certificate_pending
   ```

   `<metrics host>` is the address of the trading server's metrics listener. If either check fails,
   follow [Certificate renewal failure](certificate-renewal-failure.md).

8. **Record the emission schedule.** The values are the owner's, held in
   [production-deployment.toml](production-deployment.toml). `$START` is that file's `start`,
   00:00:00 UTC on the day that restricted mainnet trading opens. It is the origin of both emission
   period 0 and staking epoch 0. The same file's `[minter]` and `[staking]` values are the ones the
   contracts were deployed with.

   **Changes the live system.** The owner must approve the exact command, including its values, and
   a `$START` that is midnight UTC on the opening day. The `$START` below is the proposed opening
   day, which the owner has still to confirm. **Sign this instruction before `$START`, and only once
   for each log. The schedule can never be reset.**

   ```shell
   START=2027-01-01T00:00:00Z   # production-deployment.toml: start
   $ENGINE admin --config node.toml --node $API --pin $PIN init-emissions --start $START --period-budget 100000000000000000000000
   ```

   The budget is 100,000 MONKEY a period, which is 10^23 base units, and it caps the maximum supply
   at 5,256,000,000 MONKEY. `$START` and the budget must be the minter's, which
   `cast call $MINTER 'emissionsStart()(uint256)' --rpc-url $RPC` prints in seconds and
   `cast call $MINTER 'periodBudget()(uint256)' --rpc-url $RPC` in base units. The trading server
   rejects any other value, naming both, and records nothing.

   **If `$START` passes before this instruction is sequenced,** the engine rejects it as before its
   sequenced time. The trading server rejects every other start, so emissions cannot start on this
   deployment. Stop, and call the owner.

   Emissions then start only from a new deployment at a new `start`, as
   [Replace staging's contracts](#staging) describes for staging.
   - A new minter means a new MONKEY token, and therefore a new `OperatorRegistry` and staking
     contract.
   - The vault accepts its registry only once. A new registry therefore means a new vault, and every
     contract that names the vault, the registry or the schedule.
   - Deploy them from step 2 of [Deploy the contracts](#deploy-the-contracts) on, from a deployer
     key that has sent nothing, so that each address is planned again. Deploy the rotation contracts
     after them.
   - Name them in a new release configuration. Start the trading server on new data and log disks,
     with a fresh log for the new vault.

9. **Record the staking configuration,** with the same `$START`.

   **Changes the live system.** The owner must approve the exact command, including its values.
   **Sign this instruction before `$START`, and only once for each log.**

   ```shell
   $ENGINE admin --config node.toml --node $API --pin $PIN init-staking --start $START --liquidity-floor 30500000 --epoch-ms 86400000 --cooldown-ms 2419200000 --secrets-file secrets.toml
   ```

   The epoch is one day, and the cooldown is 28 days. They are the staking contract's own `epoch()`
   and `cooldown()`, in milliseconds. The liquidity floor is $30.5 million.

   - The tool reads the contract through the configuration's custody providers, only once the
     configuration's registry records it as its `staking()`. It rejects another contract or a
     different value before it signs.
   - The trading server reads the contract again, and rejects a different value before it sequences
     the instruction.
   - `--secrets-file` is the bundle delivered at step 3, whose keys fill in the providers' URLs for
     that read.
   - A rejection names both values. **Fix the command, never the contract.**

   Confirm both instructions:

   ```shell
   curl -sf $API/v1/monkey | jq '{e: .emissions, s: .staking, d: .distribution}'
   ```

   The output shows `start_ms` equal to `$START` in milliseconds, `period_budget`
   `100000000000000000000000`, `cooldown_ms` `2419200000`, `epoch_ms` `86400000` and
   `liquidity_floor` `30500000`. The engine rejects a second run of either instruction.

10. **Check checkpoints and withdrawals.** The trading server signs its first checkpoint once it has
    recorded each mirrored contract's count of events, after step 9, as step 6 describes. A few
    minutes later, `cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC` rises, and the metric
    `engine_withdrawals_paused` reads `0`. The metric reads `1` until the first reconciliation,
    which is normal. If it stays at `1`, follow [Withdrawal stalls](withdrawal-stalls.md).

    Make any test deposit only after the first checkpoint is posted. The vault's `stale_after` is a
    day. A vault that has gone that long without a checkpoint since its deployment rejects deposits
    with `CheckpointsStale`.

11. **Deposit house capital, if any.** House capital enters only through a vault deposit to the
    house, `depositToHouse`.

    **Changes the live system.** The owner must approve the amount.

    The launch amount is zero. The production genesis sets a house exposure cap floor for every
    launch market and a total floor of $61 million, so trading opens with no house capital.

## Upgrade to a new release

Use this procedure to move to a new image, a new configuration, or both. The running release is
`A`, and the new release is `B`.

A release whose requests for the keys name the protocol version that its build reads cannot receive
the keys from a running release whose requests do not. The running release cannot parse the request.

That upgrade, with rotation on or off, goes through the timelock's new-key path instead of the
`predecessor` file below. Start it from the step that boots with new keys in
[New keys](key-recovery.md#new-keys).

A release may read a function that the deployed contracts lack, or change contracts that cannot be
upgraded in place. It then needs those contracts replaced before `B` starts. In staging, replace
them as [Staging](#staging) step 4 describes, with the three staging configurations naming the new
addresses.

A trading server on a minter deployed before it had an emission start does not start. It raises
Critical `minter_outdated`, naming the minter.

1. **Prepare `B`,** as [Prepare a release](#prepare-a-release) describes. Settle the protocol
   version check in [Know before you start](#know-before-you-start), so that you know whether the
   upgrade can be undone.

2. **Name `B`.** Follow step 1 of [First deployment](#first-deployment) with `B`'s digest and
   configuration hash. With rotation on, follow steps 2 to 4 of
   [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator)
   instead.

   **Changes the live system.** The owner must approve this contract call.

   With rotation off, `setCurrentRelease` moves only the vault's release. Also move the registry's
   operator release, either by the candidacy's move to an approved `B` or by `installOperator`
   again. **Otherwise, the next `setRotation(true)` makes the vault name `A` again.** Before every
   `setRotation(true)`, confirm that the third field of `operatorInEffect()`, the operator's
   release, equals the output of `cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC`.

   Within a minute of the block becoming `finalized`, `A` raises `release_superseded`, a Critical
   alert, and keeps sequencing. The page is expected. It means that a restart of `A` would now find
   no keys.

3. **Prepare `B`'s disk.** On the new host or disk, place these:
   - `B`'s configuration, as `config.toml`;
   - a file named `predecessor` that holds `A`'s handover address as `host:port`, which is
     `tee.sealing.handover.listen`;
   - the log that you copied at step 9 of [Prepare a release](#prepare-a-release), in `/data/log`.

   Confirm that `A`'s handover port is reachable from `B`'s network. Confirm that `B`'s
   `[tee.sealing.handover]` and `[tee.sealing.secrets]` are configured in the same way as `A`'s.

4. **Start `B`.**

   **Changes the live system.** The owner must approve the deployment of this image and
   configuration, and the handing of the enclave's keys to it.

   `B` first asks `A` for the delivered secrets, without stopping `A`.
   - **`A`'s checks.** `A` checks `B`'s quote against the vendor's certificate chain and the release
     that the vault names. It checks that an admission names the standby key that `B`'s enclave
     signs its requests with. Then it sends the bundle encrypted to `B`.
   - **`B`'s check.** `B` accepts the bundle only under the signature of the operator that `B`'s
     configuration names.
   - **A failed move.** If the move fails, `B` raises `secret_missing`. Deliver the secrets to `B`
     yourself, as [Secrets](key-recovery.md#secrets) describes.
   - **When nothing moves.** `A` will not move the secrets while rotation is on. A bundle signed
     before an operator rotation does not move.
   - **The first release with the ML-DSA key.** `B` may be the first release whose configuration
     names `operator.pq_public_key`. `B` then rejects `A`'s bundle, which the secp256k1 key alone
     signed, and `secret_missing` says so. Deliver the bundle to `B` again with `--pq-key-file`, as
     [Name the key in a configuration](operator-pq-key.md#name-the-key-in-a-configuration)
     describes.

   **Admit `B`'s enclave.** `A` hands `B` neither the secrets nor the keys until an admission of
   `B`'s standby key is in `B`'s sealing directory. With rotation off, the operator key that `A`'s
   log holds signs it. With rotation on, your candidate's admin key signs it instead, as
   [Admit your enclave for a take](operator-candidate.md#admit-your-enclave-for-a-take) describes.

   1. Read `B`'s standby key and release from its console. As it starts, `B` logs
      `this enclave signs its handover requests with its standby key`, with the fields `key`,
      `pq_key_id` and `release`. While no admission names the key, `B` holds with `secret_missing`,
      and its console says that `A` keeps its secrets because no admission names the key.

   2. Sign the admission on your workstation with the operator key. The command signs offline and
      calls nothing, and prints the address that signed, which must be the operator key's.

      ```shell
      engine admin --config <B's config.toml> --key-file <operator key file> sign-admission \
        --release <release> --key <standby key> --pq-key-id <pq_key_id> --out handover-admission.json
      ```

      Use `A`'s `engine admin` when `A` is from before hybrid member messages and `B` brings them
      in. `A` reads only the admission that the earlier tool writes, without `--pq-key-id`, as
      [Know before you start](#know-before-you-start) describes.

   3. Copy `handover-admission.json` into `B`'s `[tee.sealing]` directory.

      **Changes the live system.** The owner must approve placing the admission, because it lets
      that enclave take the keys.

   `B` asks again within 30 seconds and takes the secrets. If `B` instead stopped after `A` rejected
   the keys, start `B` again once the file is in place. **An admission names one enclave's key.
   Never copy one to another host.**

   `B` then connects to `A` for the keys.
   1. `A` checks `B`'s quote in the same way, stops sequencing, and signs a final checkpoint.
   2. `A` sends the keys and the log's tail encrypted to `B`.
   3. `B` writes the log, checks that it reaches that checkpoint, seals the keys, and confirms.
   4. `A` acknowledges, and powers off.

   With rotation on, `A` is a member of the rotation set. It therefore follows `B` instead of
   powering off, and it opens none of its keys again. Once `B` serves, power `A`'s VM off if `A` is
   not standing for a later turn.

   Confirm the upgrade:

   - `B` serves `/v1/markets`.
   - `secrets-status` on `B` shows the version that `A` held.
   - `curl -sf $API/v1/attestation | jq -r .enclave_address` still prints `$SIGNER`.
   - `A`'s VM has powered off, and `release_superseded` has resolved.
   - The chain of posted checkpoints continues:
     `cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC` rises.

   The TLS key carries over, so `$PIN` is unchanged. The certificate does not carry over. `B` orders
   its own certificate for the same key, under the same ACME account, and serves it once the CA
   issues it.

5. **Watch for a page that says the handover did not finish.** If `handover_unconfirmed`,
   `handover_failed` or a rejected start of `B` appears, follow
   [If the handover does not finish](#if-the-handover-does-not-finish). **Do not stop anything.**

6. **Update the companion processes.** Point the Certificate Transparency watcher at `B`'s
   `release.toml` at once, or it raises `attestation_unverified`. Pin the benchmark worker again
   only if the pin changed. See [Companion processes](#companion-processes).

7. **Keep `A`'s disk until `B` has run for one full day,** and then wipe it. `A`'s sealed copy can
   never open again, and it holds nothing that `B` needs.

## If the handover does not finish

Use this section when `handover_unconfirmed` or `handover_failed` fires during an upgrade, or when
`B` will not start. The handover moves the enclave's keys from `A` to `B`. While it is incomplete,
sequencing may have stopped, and clients cannot trade. **Do not stop either release. Stopping `A`
before a successor holds the keys loses the keys.**

| What you see | What it means | What to do |
| --- | --- | --- |
| `handover_unconfirmed` on `A` | Sequencing has stopped, and no successor holds the keys yet. `A` keeps serving successors. | Start `B` again. |
| `handover_unconfirmed` on `B` | `B` has sealed the keys, but `A` did not acknowledge, so `A` may still be running. | Wait until `A` has powered off, and then start `B` again. |
| `handover_failed` on `A` | `A` stopped without a successor, and its keys no longer open. | Follow [The running release stopped](key-recovery.md#the-running-release-stopped). |
| `B` holds with `secret_missing`, or will not start, saying that no admission names its standby key | `A` hands nothing to an enclave that the operator has not admitted. | Admit `B`'s enclave, as step 4 of [Upgrade to a new release](#upgrade-to-a-new-release) describes. |
| `B` will not start, naming a log that does not reach the checkpoint | The log on `B`'s disk ends before `A`'s final checkpoint. | Copy the log again, as step 9 of [Prepare a release](#prepare-a-release) describes, and start `B` again. |

**How to tell it is resolved.** `B` serves `/v1/markets`, `release_superseded` has resolved, and
`latestSeq()` rises, as step 4 of [Upgrade to a new release](#upgrade-to-a-new-release) describes.

**When to escalate.** If `handover_failed` fires, tell the owner at once. New keys need the
timelock, and its delay runs against the vault's exit period.

## Roll back

Use this section when a new release must be undone. Choose the case that matches where the upgrade
stands.

### `A` is still running and `B` has not taken the keys

To call the upgrade off:

1. The timelock calls `setCurrentRelease` again, with `A`'s digest and configuration hash, as step 1
   of [First deployment](#first-deployment) describes. With rotation on, follow the rollback in
   [Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator)
   instead.

   **Changes the live system.** The owner must approve this contract call.

   The call starts another generation. `A`'s sealed keys belong to an earlier generation, so `A`
   keeps raising `release_superseded`.

2. To make `A` safe to restart again, start a fresh copy of `A`'s image and configuration. Give it a
   `predecessor` file that points at the running `A`, as step 4 of
   [Upgrade to a new release](#upgrade-to-a-new-release) describes.

   **Changes the live system.** The owner must approve this deployment.

   The fresh copy serves, and `release_superseded` resolves. The old VM powers off. With rotation
   on, the old VM follows the fresh copy instead, so power it off yourself.

### `B` has the keys and is running

Rolling back is then another upgrade, to `A`'s release.

1. Check the protocol version rule in [Know before you start](#know-before-you-start). If `B`
   activated a newer protocol version, no rollback is possible. Ship a fix as a further release,
   `C`.
2. Check the release notes in [Know before you start](#know-before-you-start). If `B` brought in a
   change that `A` cannot take the keys across, such as X-Wing, the hybrid identity or wrapped
   requests, `A` cannot receive the keys from `B`. Start `A` with new keys, as
   [New keys](key-recovery.md#new-keys) describes, and skip step 3.
3. Follow [Upgrade to a new release](#upgrade-to-a-new-release) with `A`'s image and configuration
   as the new release. The vault names it in a new generation, so `A` receives the keys afresh from
   `B`.

   Give `A` a disk with the log alone, as that procedure's step 3 does, never `B`'s
   `/data/snapshots`. A release will not start on a recovery cache in a format that it does not
   read, with `signed snapshot payload is malformed` or `unsupported paired recovery format`. An
   earlier release may not read the caches that `B` wrote, such as one that carries unpaid
   withdrawals.

   If `A` stops with that error, move `/data/snapshots` aside, and start it again. It replays the
   whole log, and rebuilds its history index.

### A configuration value in `B` is the problem

A wrong feed, limit or provider in `B`'s configuration also needs a new release, because a running
trading server's configuration cannot be changed. A secret's value is not a configuration value.
Rotating a secret needs a delivery and a restart, but no new release, as
[Secrets](key-recovery.md#secrets) describes.

## Companion processes

These processes run outside the enclave, and none of them holds the enclave's keys.

### The benchmark worker

With `[benchmarks]` in the configuration, the trading server charges no rollover after a start until
a signed snapshot of the publishers' rates has applied. The benchmark worker fetches and signs those
snapshots.

- **A start that finds a daily rollover unpaid** waits for the snapshot before it sequences ordinary
  instructions. The missed rollovers are then charged at its rates.
- **A start with every rollover paid,** such as a turn's handover, sequences at once. It waits only
  if its next rollover comes before the snapshot does.

1. On a host of its own, with `OPERATOR_KEY_FILE` set for this process alone, start the worker.

   Once the configuration names `operator.pq_public_key`, also set `OPERATOR_PQ_KEY_FILE` to the
   operator's ML-DSA-65 key file. Set `OPERATOR_PQ_PASSPHRASE_FILE` to a file whose first line is
   its passphrase, or `OPERATOR_PQ_PASSPHRASE` to the passphrase.

   The worker runs unattended, so it cannot ask for the passphrase. Without the key file, it signs
   nothing. [Run the workers](operator-pq-key.md#run-the-workers) says how to keep these files.

   **Changes the live system.** The worker signs benchmark rates with the operator's key and
   sequences them into the live engine, so the owner must approve starting it and the key that it
   signs with.

   ```shell
   $ENGINE admin --config node.toml --node $API --pin $PIN sync-benchmarks --watch
   ```

   Start it before the trading server, or as soon as the trading server serves its attestation. The
   worker retries until the trading server answers.

2. Restart the worker after every restart of the trading server that changes the pin.

- **With `--watch`,** the worker fetches and signs every `benchmarks.interval`, which is hourly in
  the template. A failed fetch is then retried, and a late publication arrives before the rollover.
  It also signs before each rollover, and at once when the trading server's rollover schedule
  changes.
- **A failed or rejected submission** is retried within 10 seconds.
- **Without `--watch`,** the worker signs one snapshot and exits.
- **A shared nonce.** An administrative instruction signed while the worker fetches uses the
  worker's nonce. The worker's pending submission is then rejected, and the worker fetches and signs again, up to three
  times. That keeps out a snapshot fetched under an older schedule.
- **The binary options worker** signs with the same key, and uses the same nonces.

After a long outage, a snapshot carries every missed day, up to 16,384 observations. **The trading
server may reject the snapshot as too large, with status 413. A trading server waiting for a
snapshot then stays held until `api.max_body_bytes` is raised, which needs a new release.**

The worker raises `benchmark_sync_failed`, `benchmark_fetch_failed`, `benchmark_sync_pending` and
`benchmark_rate_refused`. It reads a webhook's URL only from an environment variable that the
configuration names with `url_env`, never from a delivered secret.

The production template's `[alerts]` routes name delivered secrets with `url_secret`. A production
build rejects `url_env` in the trading server's configuration. **Under a production configuration,
the worker therefore posts no alert. Its alerts appear only in its own log, so watch that log.**

The worker keeps its own alert outbox beside the trading server's, in a directory named after the
outbox directory with `-benchmark-worker` added. For the production template's `/data/alerts`, the
directory is `/data/alerts-benchmark-worker`.

The worker opens the outbox before it signs anything. The path must therefore be creatable, writable
by the worker's user, and persistent on the worker's own host. **If it is not, the worker exits with
an error naming the path, and signs nothing. A restarted trading server then sequences no ordinary
instruction until a snapshot arrives.**

### The binary options worker

In protocol version V107 and later ([version list](../../crates/core/src/protocol/versions.rs)),
binary options trade only while their underlyings' volatility levels are set. A second worker of the
same kind sets them: `engine admin sync-binary-vol --watch`, with `[binary_vol]` in the
configuration, which `config/benchmark-publishers.toml` carries.

- **Deploy it as the benchmark worker is deployed:** a service of its own with `OPERATOR_KEY_FILE`,
  the trading server's pin, and its own alert outbox. The outbox is in a directory named after the
  outbox directory with `-binary-vol-worker` added.
- **Its ML-DSA-65 key.** Once the configuration names `operator.pq_public_key`, it uses the
  ML-DSA-65 key file and its passphrase as the benchmark worker does.
- **Approval.** The owner approves the worker once, and not each level that it signs.

[Binary options](binary-options.md) gives what it does, its alerts, and what to do when its source
fails.

### The Certificate Transparency watcher

Run the watcher on a host independent of the trading server's, and start it before the first
certificate is issued. Its configuration template is `config/ct-watch.toml`. Its `node.enclaves`
names the vault's `checkpointSigner()` and, with rotation on, each member's registered standby key;
it learns no key from any other enclave.

```shell
$ENGINE ct-watch --config ct-watch.toml
```

[`unattested_certificate`](unattested-certificate.md) covers its alerts.

### Monitoring and archive mirrors

- **Prometheus** scrapes the trading server's metrics listener and the watcher's, with the rules in
  `ops/prometheus/engine-node-rules.yml`. Route its alerts to a receiver other than the trading
  server's own webhook. The Grafana dashboard is `ops/grafana/engine-node.json`.
- **Two archive mirrors** that do not share a failure each run the download loop in
  [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it). A
  standby and a successor operator read the log from them when the trading server is down.

## Staging

Staging runs each release for 24 hours before production does. Three operator guests on the SEV-SNP
host, A, B and C, take daily turns on Arbitrum Sepolia, with contracts of their own.

- **Each guest has its own configuration in the release:** `staging.toml` for A, the registry's
  initial operator, `staging-b.toml` for B and `staging-c.toml` for C.
- **The three differ only** in each member's admin key, API name and relayers, so all three start on
  the same log.
- **They differ from `production.toml`** in the chain, the contracts, accounts and providers, the
  domain, the CPU floor, the proxy in front of the guests' APIs and the rotation switch. The switch
  is on from staging's first release.

The SEV-SNP host's firmware reports TCB[SNP] 0x1C, one below AMD's floor for EPYC 8004, until its
provider updates it. Staging's configurations take 0x1C and production's take 0x1D, so a release has
two manifests. In staging, every `--release` argument and every `[config_hashes]` entry, in this
runbook and the ones it links, is `release-staging.toml`'s, and in production `release.toml`'s.
**Production cannot run on this host until its firmware reports 0x1D.**

1. **Set staging up once.** Run [Deploy the contracts](#deploy-the-contracts) and
   [Deploy the rotation contracts](#deploy-the-rotation-contracts) against Arbitrum Sepolia, with
   two changes:
   - staging's own registry bounds in place of the file's (sub-step 1);
   - staging's own `$START` in place of the file's `start` in the minter's deployment. It is a whole
     hour far enough ahead to reach and sign sub-step 6's instructions before it.

   A configuration with `operator.rotation_enabled = true` is refused at start while the registry's
   rotation is off. Staging's configurations turn rotation on, so turn it on before A's first start:
   1. Give the registry staging's own parameters and bounds in step 5 of
      [Deploy the contracts](#deploy-the-contracts), in place of the file's. The bounds cannot
      change after the registry is deployed, and production's forbid these values:
      - a minimum self-bond of 0, since no candidate holds MONKEY before the engine emits it;
      - a one-day epoch, the shortest that a schedule allows. The registry's election period, its
        epoch, can then be closed with `closeEpoch()` a day after the registry's deployment. Closing
        it adopts the first rotation set;
      - a finality margin of 0, so that a set takes effect seven days after the epoch's close
        adopts it.

      Staging's parameters are `"(86400,0,100,2500,25,0,259200)"`. Its lowest values are
      `"(86400,0,0,0,1,0,3600)"`. Its highest are
      `"(2419200,604800,10000,10000,100,<MONKEY's maximum supply in base units>,1209600)"`.
   2. Have the timelock name A's release on the vault with `setCurrentRelease`, using the hash of
      `staging.toml`. Have it approve each member's release for its candidate with
      `setReleaseApproval`, using the hash of its own file.
   3. Register each member as a candidate with steps 1 and 5 to 7 of
      [Stand for election](operator-candidate.md#stand-for-election). Use its `$DIGEST` and its
      `$CONFIG_HASH` from `release-staging.toml`, and its admin key's authorisation. Register it
      with a bond of 0, its API name, and its handover endpoint on the host's bridge.

      Sub-step 2 approved the releases, and the members stake in sub-step 8. A's candidate account
      is its admin key, which is the registry's initial operator.
   4. Move A's candidacy to its release with `setRelease`, which replaces the placeholder release
      that the registry deployed with. Check that the release in `operatorInEffect()` equals the
      vault's `currentRelease()`.
   5. Have the timelock turn rotation on with `setRotation(true)`, then call the vault's
      `syncRelease()`.
   6. Run [First deployment](#first-deployment) for A from its step 2, with A's `staging.toml` as
      `node.toml`, once the block of sub-step 5 is final.
      - **The release and the signing key.** Sub-step 2 named A's release, and the vault rejects
        `setCurrentRelease` while rotation is on. With rotation on, `setSigner` accepts only the
        enclave that the operator's candidacy names. A's candidate account therefore first calls the
        registry's `setEnclave` with the enclave address that A's attestation names.
      - **The emission start.** For steps 8 and 9, `$START` is staging's own, the start that its
        minter was deployed with. `cast call $MINTER 'emissionsStart()(uint256)'` prints it in
        seconds. It is not `production-deployment.toml`'s `start`.
      - **Refusals.** The engine rejects a start before its sequenced time. The trading server
        rejects an emission start other than the minter's. A rejected instruction records nothing.
      - **A start that passes.** If the start passes before step 8 is sequenced, replace staging's
        contracts as step 4 describes, with a later start. If it passes after step 8 but before step
        9, choose a later start for step 9 alone, and have the owner approve it again.
      - **Why staging's start differs.** Step 8's midnight start applies to production alone.
        Staging's members earn their stake from staging's emissions, and a log records its schedule
        once. With production's start, the day that mainnet trading opens, no member could stake and
        no turn would rotate before that day.
   7. Start B and C as members, as [Prepare a member](operator-candidate.md#prepare-a-member)
      describes, and deliver their secrets.
   8. Give each member votes and a promotable standby key. Closing the epoch does not adopt a member
      without them.
      - A test trader earns MONKEY with a realised loss in an emission period after
        `init-emissions`. It claims the MONKEY from the minter once a checkpoint holds it.
      - The trader gives each candidate an equal share. The candidate stakes it and delegates it to
        itself with steps 2 to 4 of [Stand for election](operator-candidate.md#stand-for-election).
      - Each member's enclave seals a standby key, and pages `standby_unregistered` with its
        registration. Its candidate sends the registration, as
        [Register your standby key](operator-candidate.md#register-your-standby-key) describes.
      - The timelock gives every member's standby key a root vouch in one batch, as step 3 of
        [Register your standby key](operator-candidate.md#register-your-standby-key) describes. A
        strike of the first epoch then still leaves the members promotable.
   9. Once the registry's epoch has ended, call its `closeEpoch()`. Closing the epoch adopts the
      three as a rotation set, which takes effect seven days later, the registry's notice with a
      finality margin of 0. Draw each turn from its draw deadline, as
      [Draw a turn](operator-candidate.md#draw-a-turn) describes. The first turn that rotates is the
      first whose draw deadline falls after the set takes effect.
2. **Run each release in staging first.** Follow
   [Upgrade to a new release](#upgrade-to-a-new-release) on staging's guests and vault. Upgrade
   production only once the release has run in staging for 24 hours.

   A release may read a function that staging's deployed contracts lack. Or it may change contracts
   that cannot be upgraded in place, such as the minter, the staking contract or the operator
   registry. It then runs in staging only after step 4 has replaced staging's contracts, and the
   three staging configurations name the new addresses.

   The first release that reads the minter's emission start is one such release. On an older minter,
   its trading server does not start, and raises Critical `minter_outdated`, naming the minter.
3. **Prove a rollback in staging** before you need one in production, with [Roll back](#roll-back).
4. **Replace staging's contracts** when a fix cannot apply to the deployed ones. The vault accepts
   its registry once. A new registry therefore needs a new vault, and every contract that names the
   vault, the registry or the schedule.
   - **Keep** the Safe, the timelock, the mock USDC, the seed relay and receiver, the sub-account
     factory, and the vault's ML-DSA-65 verifier and key store.
   - **Deploy the rest** from a deployer key that has sent nothing, so that each address is known
     before its deployment. Deploy them in this order: the vault, the minter, the registry, the log
     heads, the operator schedule, the parameter vote, the fault proof, the input proof, and the
     registry lens. The lens's only constructor argument is the registry.
   - **Name the new fault proof and input proof in the new vault.** The new vault names their
     planned addresses as its dispute contracts, as step 3 of
     [Deploy the contracts](#deploy-the-contracts) describes. Check the deployed addresses against
     them, as steps 6 and 7 of
     [Deploy the rotation contracts](#deploy-the-rotation-contracts) describe.
   - **Wire them in one timelock batch,** with the calls in step 6 of
     [Deploy the contracts](#deploy-the-contracts) and steps 4 and 8 of
     [Deploy the rotation contracts](#deploy-the-rotation-contracts).
   - **Name the new addresses** in the three configurations, with the input proof in
     `[checkpoints] input_proof`. Staging's configurations leave that key out until this step
     deploys an input proof, because no input proof serves staging's current vault.
   - **List the new vault, log heads, schedule and registry** in the host's `relay.json`, and the
     vault in `screen.json`.
   - **Run step 1 again,** with new data and log disks for every guest.

Every step that changes staging needs its own approval, as the same step in production does. **An
approval for a step in staging does not cover that step in production.**

### Staging's stand-ins

Until the owner's accounts exist, staging runs on the stand-ins below. Each is named in the
configurations, so replacing one needs a new release.

| Need | Stand-in | Replaced by |
| --- | --- | --- |
| Custody providers | Keyless public endpoints: Offchain Labs, Tenderly and thirdweb on Arbitrum Sepolia, and PublicNode, Tenderly and thirdweb on Sepolia for the seed relay | Three keyed providers on each chain |
| API names | `a.57-128-216-240.sslip.io`, `b.57-128-216-240.sslip.io` and `c.57-128-216-240.sslip.io`, which sslip.io resolves to the host. sslip.io allows no CAA record. | Names under the owner's domain, with CAA records |
| Signing endpoint | `relay.57-128-216-240.sslip.io`, on the host | Each operator's own checkpoint endpoint |
| Screening source | `screen.57-128-216-240.sslip.io`, on the host, which clears every account | The screening provider the owner chooses |
| Archive | No bucket. The archive keys are never delivered, so nothing is uploaded and each guest keeps every segment. `archive.57-128-216-240.sslip.io` answers 404 for every object. | The owner's R2 bucket |
| Market data | Coinbase and Kraken need no key. The vendor keys are not delivered, so the FX, index, commodity and share markets have no price, and `secret_missing` pages for each key. | Staging's own vendor accounts |
| Alert webhooks | None delivered. Each guest's pages appear only in its serial console log. | The owner's webhook URLs |
| Beacon node | ChainSafe's public Lodestar node for Sepolia, `lodestar-sepolia.chainsafe.io`. When an epoch's first slot has no block, the finalized block is an earlier one. The node then answers 500 for its state until the next epoch finalizes. `seed_relay_failed` can therefore page for up to an epoch, and then clear. | Each operator's own beacon node |

The signing endpoint and the screening source run on the host as the systemd units `staging-relay`
and `staging-screen`, from `~/staging` (`relay.py` and `screen.py`, each with its JSON
configuration). They listen on loopback, behind Caddy, which holds their certificates.

The guests sit on a bridge of their own on the host, `snpbr0` at `10.77.0.1/24`, at `10.77.0.11`,
`10.77.0.12` and `10.77.0.13`. Each guest therefore sees every other member at its own address. Each
member's registered handover endpoint is its bridge address and port 9471.

HAProxy holds the host's port 443, and does these things:

- It routes each guest's API name to that guest's API port by the TLS server name, without
  terminating TLS. Each enclave therefore answers its own certificate authority's TLS-ALPN-01
  validation.
- It sends each guest a PROXY protocol v2 header naming the client, which the configurations trust
  from the bridge's address alone.
- It routes every other name to Caddy.

The two services on the host work as follows:

- **The signing endpoint** holds each member's checkpoint, log-head, liveness and seed relayer keys
  in `relayer-keys.json`.
  - It signs an `eth_sendTransaction` only when the request's token is the member's, `from` is one
    of that member's relayers, and `to` is a staging contract.
  - `relay.json` lists those contracts for each chain. A new contract that members send to, such as
    a replacement seed relay or receiver, must be listed there before they send.
  - It forwards a fixed list of reads to public endpoints.
  - Each member's token is in `relay-token-<member>`, delivered to that member's enclave as both
    `checkpoint_rpc_key` and `seed_relay_rpc_key`.
- **The screening source** signs each answer with staging's own key, `screen.key`, whose address is
  `access.source`. It takes requests only with the token in `screen-token`, delivered to every
  member as `screening_key`. **It screens nothing. Never name its key in a production
  configuration.**

To restart either, run `sudo systemctl restart staging-relay` or
`sudo systemctl restart staging-screen`, and read its log with `sudo journalctl -u staging-relay`.

A trading server keeps the token that it started with until it restarts, as
[Secrets](key-recovery.md#secrets) describes. To replace a member's relay token:

1. Add a file that holds the new token to `relay.json`'s `members`, with the same relayers as the
   old file's entry.
2. Restart `staging-relay`, which then accepts both.
3. Deliver the new value to the member's enclave, and restart the member.
4. Remove the old file from `relay.json`, and restart `staging-relay`.

The screening source accepts one token. A new `screen-token` therefore rejects every member's
screening until each member has the new value and has restarted.

- **`staging-net`.** The host's own setup is the systemd unit `staging-net`, which runs
  `~/staging/net-up.sh` at boot. It creates the bridge and the TAP devices `snp-a`, `snp-b` and
  `snp-c`, attached to it. It sets up NAT from the bridge, and lets forwarding past Docker's
  `FORWARD` policy.
- **`staging-dhcp`** runs dnsmasq on the bridge. It gives each guest its fixed address by its MAC
  address, `52:54:00:77:00:11`, `52:54:00:77:00:12` and `52:54:00:77:00:13`, and resolves names
  through the host.
- **Launch each guest** with `scripts/snp-launch.sh --tap snp-a,52:54:00:77:00:11`, and likewise for
  B and C. It then keeps the address that its registered handover endpoint names.
- **HAProxy's configuration** is `/etc/haproxy/haproxy.cfg`, with one backend for each guest, such
  as `server a 10.77.0.11:8080 send-proxy-v2`.
- **`~/staging/README.md`** lists every unit and its files.

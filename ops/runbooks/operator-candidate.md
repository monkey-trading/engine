<!-- prose-check -->
# Standing as an operator candidate

Use this runbook in these cases:

- when you stand for election as the operator;
- when you take daily turns as a member of the rotation set;
- when you hold the operator's role, and must hand it on or upgrade it.

It also covers the alerts that a member's trading server raises around a turn, parameter votes and
operator faults. [Running as a standby](standby.md) covers running a standby.

Read [Reference](reference.md) first, because this page uses its variables and its pattern for
timelock calls. Commands and their output call a running trading server a node.

- [How the operator is chosen](#how-the-operator-is-chosen)
- [Variables](#variables)
- [What a candidate needs](#what-a-candidate-needs)
- [The candidate's configuration](#the-candidates-configuration)
- [Stand for election](#stand-for-election)
- [Withdraw a candidacy](#withdraw-a-candidacy)
- [Register the incumbent before rotation is turned on](#register-the-incumbent-before-rotation-is-turned-on)
- [Take over after an election](#take-over-after-an-election)
- [Handing over to the next operator](#handing-over-to-the-next-operator)
- [Upgrade while you are the operator](#upgrade-while-you-are-the-operator)
- [Daily turns](#daily-turns)
- [Minute-scale liveness](#minute-scale-liveness)
- [Parameter votes](#parameter-votes)
- [Operator faults](#operator-faults)

## How the operator is chosen

The operator runs the enclave's host, holds the admin key, and is chosen on chain. Stakers delegate
amounts of their MONKEY to candidates. Anyone may close an election epoch, and closing it elects
the eligible candidate with the most delegated stake.

**Rotation is off at launch.** Until the timelock turns rotation on, the deployer is the only
operator, and none of the election steps on this page has any effect.

The launch registry names a schedule, `OperatorSchedule`. Once rotation is on, the registry
therefore rotates the operator in daily turns instead of electing one, as
[Daily turns](#daily-turns) describes. Every turn still uses the registration, handover and upgrade
procedures that the sections before it describe.

The registry's launch parameters are these:

| Parameter | Launch value |
| --- | --- |
| Election epoch | 14 days |
| Finality margin, added to the seven-day notice | 1 day |
| Eligibility | 1% of the votes of the listed candidates that a close may take by votes |
| Quorum | 25% of the votes for listed candidates |
| Candidate cap | 25 candidates |
| Minimum self-bond | 0.1% of MONKEY's maximum supply |
| Liveness timeout | 3 days |

The candidates that a close may take by votes are the listed ones whose self-bond meets the minimum
and, once a schedule is named, that hold a promotable standby key. Stake that votes for no listed
candidate, whether undelegated or delegated to another address, counts towards neither share. A
candidate with no votes is never eligible.

The deployed values are the ones that count. To read them, run:

```shell
cast call $REGISTRY 'parameters()(uint64,uint64,uint16,uint16,uint16,uint256,uint64)' --rpc-url $RPC
```

The command prints these values, in order:

1. the epoch length and the finality margin, in seconds;
2. the eligibility share and the quorum, in basis points;
3. the candidate cap;
4. the minimum self-bond, in MONKEY base units;
5. the liveness timeout, in seconds.

Every time that the registry uses is in seconds.

## Variables

The procedures on this page use these variables, as well as those that
[Variables](reference.md#variables) sets up:

```shell
export STAKING=$(cast call $REGISTRY 'staking()(address)' --rpc-url $RPC)
export SCHEDULE=$(cast call $REGISTRY 'schedule()(address)' --rpc-url $RPC)
export MONKEY=$(cast call $MINTER 'monkey()(address)' --rpc-url $RPC)
export CANDIDATE=<candidate address>
export VOTE=<vote contract>
```

`<candidate address>` is the address of the candidate account. `<vote contract>` is the address in
`custody.evm.staking.registry.vote.contract`. `$SCHEDULE` is the zero address while the registry
names no schedule. In the commands below, `<candidate>` is the Foundry keystore that holds the
candidate account's key.

## What a candidate needs

| Need | Detail |
| --- | --- |
| A bare-metal AMD SEV-SNP host | The candidate's own host, started with the image's launch flags, as [Deploy and rollback](deploy-and-rollback.md) describes, and with a data disk. |
| A hostname and a CAA record | The candidate's `apiHostname` needs DNS, port 443 forwarded unmodified to the trading server, and a CAA record that names the chosen certificate authority and TLS-ALPN-01, as [Before the first certificate](certificate-renewal-failure.md#before-the-first-certificate) describes. The enclave orders its certificate for this name under the ACME account that moves with the keys. |
| Its own custody providers | At least three providers, run by different operators, that serve archive state back to the vault's deployment block. The quorum that credits deposits is the candidate's own choice, which is why the timelock approves each release. |
| Its market-data accounts and secrets | The venues and vendors in its configuration, with their API keys. The launch operators share one account for each of Massive and Alpaca, so a launch candidate takes those keys from the other operators. No secret moves from the incumbent through the trading server. The candidate delivers the secrets to its own enclave, as [Secrets](key-recovery.md#secrets) describes. |
| A checkpoint endpoint and a funded relayer | The candidate's own, as [Checkpoint endpoint](feed-and-custody-failures.md#checkpoint-endpoint) describes. |
| A seed relayer | Ethereum providers, a beacon node, and a funded relayer key that is separate from the checkpoint relayer's, as [Seed relay](seed-relay.md) describes. |
| The log archive's keys | The deployment's bucket keys, `archive_access_key_id` and `archive_secret_access_key`, delivered with the candidate's other secrets. Every member uploads to the deployment's one bucket, as [Log archive](log-archive.md) describes. |
| An alert receiver | `[alerts.critical]` is required with real attestation. |
| An admin key pair | An ECDSA key, made and kept offline, ideally on a hardware wallet, and an ML-DSA-65 key in a passphrase-encrypted file of its own, which `engine admin pq-keygen` writes, as [The operator's ML-DSA-65 key](operator-pq-key.md) describes. Both halves sign the candidate's registration, and the registry records the pair. An election, an installation or a turn names the pair, and from the turn or the effective time the current operator signs every instruction with both halves: `engine admin --ledger` signs the ECDSA half on a Ledger, and `--pq-key-file` gives the ML-DSA-65 half. |
| A candidate account | An Arbitrum account that holds the self-bond in staked MONKEY, and ETH for gas. It may differ from the admin key. While its candidate is the current operator, the candidate account can also move the vault's release to any release that the timelock approved for it, and the current operator cannot deregister to revoke that power. Keep the candidate account like the admin key: offline, on a hardware wallet or behind a multisig. |
| A Certificate Transparency watcher | Run on a host that is independent of the trading server's, and started before the first certificate is issued. |
| An archive mirror | At least one store that does not share a failure with the trading server. A successor reads the log from the mirrors when the trading server is dead. |

## The candidate's configuration

The candidate's trading server must start on the log that the incumbent wrote. Everything that the
log records must therefore match the running log, and everything else is the candidate's own.

Start from [production-node.toml](production-node.toml). Add the result to the repository as a file
of its own under [config/release/](../../config/release). Each release ships every file there, with
its SHA-256 in the release's `release.toml`, so that a verifier and the console accept the
candidate's trading server. A staging candidate's SHA-256 is in `release-staging.toml` instead, as
[Staging](deploy-and-rollback.md#staging) describes.

| Must equal the running log | The candidate's own |
| --- | --- |
| `[genesis]`: the launch genesis, including the close-spread ceilings and staking, and `[genesis.carry]`'s `vault` when the launch log carried another log's state | `node.listen`, the `[api]` limits and origins, and `[api.tls.acme]` with its hostname and contact |
| `node.auth = "eip712"`, `custody.chain_id` and `custody.vault` | The `[custody.evm]` providers and their credentials, and the `[checkpoints]` endpoint and relayer |
| The `[custody.evm.staking]` contract and registry addresses, with its `deployment_block` when the launch log carried another log's state | The `[feeds]` venues, vendors and symbols, and the names of their secrets |
| The `[access]` `source` and `max_age`, which the log records once | The `[time]` servers, `[metrics]`, `[alerts]`, and the `[access]` endpoint |
| | `operator.public_key` and `operator.pq_public_key`, which are **the two halves of the candidate's own admin key pair**, the `[tee.sealing]` directory, and the handover listener |

The log records the incumbent's pair until the election takes effect. A configuration that names the
admin key pair of a pending election, on the same chain and vault, is accepted.

Name the vault's input proof in `[checkpoints] input_proof`, as every member's configuration does. The
log does not record it, so a configuration without it still starts. Without it, the trading server can
sign a checkpoint that leaves out an event older than the input proof's allowed lag. Anyone can then
prove that checkpoint stale, which strikes it and takes your whole self-bond.

A start whose configuration differs from what the log records is refused with `log_recovery_failed`.
The timelock approves the configuration's hash, so every change after the approval needs a new
approval.

## Stand for election

Use this procedure to register a candidacy and have its release approved, so that the candidate can
be elected or adopted into a rotation set.

1. Make a release that ships the candidate's configuration, as
   [Prepare a release](deploy-and-rollback.md#prepare-a-release) describes. Keep two values from its
   `release.toml`, or in staging its `release-staging.toml`: `$DIGEST`, the 48-byte `launch_digest`,
   and `$CONFIG_HASH`, the candidate's configuration's entry in `[config_hashes]`.

2. Stake the self-bond from the candidate account.

   **Changes the live system.** The owner must approve these transactions. They spend the
   candidate's own funds, and the owner decides whether this party may stand.

   ```shell
   cast send $MONKEY 'approve(address,uint256)' $STAKING $AMOUNT \
     --rpc-url $RPC --account <candidate>
   cast send $STAKING 'stake(uint256)' $AMOUNT --rpc-url $RPC --account <candidate>
   ```

   `$AMOUNT` is the MONKEY to stake, in base units. New stake is undelegated until a delegation
   gives it a candidate.

3. Delegate the stake.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $STAKING 'delegate(address,uint256)' $CANDIDATE $AMOUNT \
     --rpc-url $RPC --account <candidate>
   ```

   Delegating to the candidate itself is optional, and any amount up to the undelegated stake may be
   delegated. Votes may come from any staker.

4. Confirm the stake and the delegations:

   ```shell
   cast call $STAKING 'stakes(address)(uint256)' $CANDIDATE --rpc-url $RPC
   cast call $STAKING 'delegationsOf(address)((address,uint256)[])' $CANDIDATE --rpc-url $RPC
   ```

   The first command prints a stake of at least the bond, and the bond must be at or above the
   minimum self-bond. The second command lists the delegations that the candidate account made.

5. Deploy the admin key pair's ML-DSA-65 key into the key store of the vault's verifier. The
   registry checks the registration's ML-DSA-65 half through the verifier the vault names, and the
   verifier reads the key's expanded form from that store. Anyone may deploy a key, and a key
   already stored is left as it is.

   **Changes the live system.** The owner must approve this transaction. It costs about 19.4 million
   gas.

   ```shell
   PQ_KEY=0x$(jq -r .public_key <admin pq key file> | base64 -d | xxd -p | tr -d '\n')
   KEY_STORE=$(cast call $(cast call $VAULT 'pqVerifier()(address)' --rpc-url $RPC) 'keyStore()(address)' --rpc-url $RPC)
   cast send $KEY_STORE 'deploy(bytes)' $PQ_KEY --gas-limit 25000000 --rpc-url $RPC --account <candidate>
   cast call $KEY_STORE 'halves(bytes32)(address,address)' $(cast keccak $PQ_KEY) --rpc-url $RPC
   ```

   `<admin pq key file>` is the file `engine admin pq-keygen` wrote. The last command prints two
   nonzero addresses. If the vault's timelock has since pointed the vault at another verifier,
   deploy the key into that verifier's store.

6. Have both halves of the admin key pair authorise the candidate. Both sign one EIP-712
   authorisation. It names this candidate, the admin key's address, its ML-DSA-65 key's id and the
   key's next authorisation nonce.

   No one can therefore register a key that the candidate did not choose. No ECDSA authorisation
   can be paired with another ML-DSA-65 key. `engine admin sign-registration` computes the digest
   for the registry that the configuration names, on its chain, and signs it with both halves,
   offline:

   ```shell
   NONCE=$(cast call $REGISTRY 'authorizationNonce(address)(uint256)' <admin key address> --rpc-url $RPC)
   engine admin --config <config> --ledger --pq-key-file <admin pq key file> \
     sign-registration --candidate $CANDIDATE --nonce $NONCE
   ```

   It prints the digest, the admin key's address and ML-DSA-65 key id, `adminPqKey`, `signature` and
   `pqSignature`. Set `PQ_KEY`, `SIG` and `PQ_SIG` to the last three. For a key file instead of a
   Ledger, replace `--ledger` with `--key-file <admin key file>`. Check that the printed digest is
   the registry's:

   ```shell
   cast call $(cast call $REGISTRY 'registrationCheck()(address)' --rpc-url $RPC) \
     'registrationDigest(address,address,bytes32)(bytes32)' \
     $CANDIDATE <admin key address> $(cast keccak $PQ_KEY) --rpc-url $RPC
   ```

   The digest includes the admin key's authorisation nonce, so a signature registers once. Each
   registration under the key moves the nonce. A signature made before it, for this or another
   candidate, is refused.

   Sign again after any registration under the key, and register soon after signing. A
   registration needs the registry to follow a vault (`setCustody`), whose verifier it reads.

7. Register the candidacy from the candidate account.

   **Changes the live system.** The owner must approve this transaction. It locks the bond.

   ```shell
   cast send $REGISTRY 'register((address,bytes,address,uint256,bytes,bytes32,string,string),bytes,bytes)' \
     "(<admin key address>,$PQ_KEY,<enclave>,$BOND,$DIGEST,$CONFIG_HASH,<api hostname>,<handover endpoint>)" \
     $SIG $PQ_SIG \
     --rpc-url $RPC --account <candidate>
   ```

   - `<enclave>` is the address that a standby of this release would register. It matters only to a
     takeover after a liveness promotion, and `setEnclave` replaces it then, as
     [Running as a standby](standby.md) describes. Use the address of a rehearsal boot of this
     release, or any address you control.
   - `$BOND` is the self-bond, in MONKEY base units.
   - `<api hostname>` is the candidate's API hostname, such as `api.candidate.example`.
   - `<handover endpoint>` is the `host:port` at which a successor reaches the trading server's
     `tee.sealing.handover.listen`, such as `candidate.example:9471`.

   The transaction reverts with one of these errors:

   - `AlreadyRegistered`, when the candidate account already has a candidacy;
   - `BondBelowMinimum`, when the bond is below the minimum self-bond;
   - `AdminKeyTaken`, when another candidate registered the admin key;
   - `AdminPqKeyTaken`, when another candidate registered the ML-DSA-65 key;
   - `AdminKeyPaired(<id>)`, when the admin key was first registered with the ML-DSA-65 key `<id>`.
     An admin key's address stays paired with its first ML-DSA-65 key for good, so to change the
     ML-DSA-65 key, register a new admin key address with it;
   - `UnauthorizedAdminKey`, when either signature is not the admin key pair's over this candidate,
     the pair and the key's current nonce. That includes an ML-DSA-65 key that the verifier's store
     does not hold;
   - `VaultNotSet`, when the registry follows no vault yet;
   - `InvalidEndpoint`, when the hostname or the handover endpoint is not acceptable.

8. Confirm the registration:

   ```shell
   cast call $REGISTRY 'candidateOf(address)((address,bytes32,address,uint256,bytes32,uint64,string,string))' \
     $CANDIDATE --rpc-url $RPC
   cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)
   ```

   The first command prints the registration. Its second field is the ML-DSA-65 key's id,
   `cast keccak $PQ_KEY`, and its fifth, the release, equals the hash that the second command
   prints.

9. Have the timelock approve the release for the candidacy, with the pattern in
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   and this target and data.

   **Changes the live system.** The owner must approve this contract call. The owner reviews the
   published configuration first, including its providers, vendors and hostname, because this
   approval is what makes the candidate eligible.

   ```shell
   TARGET=$REGISTRY
   DATA=$(cast calldata 'setReleaseApproval(address,bytes,bytes32,bool)' \
     $CANDIDATE $DIGEST $CONFIG_HASH true)
   ```

   A release belongs, for good, to the first candidate that the timelock approves it for or
   installs on it. The deployment's release belongs to the deployment's operator. The call reverts
   with `ReleaseTaken(<owner>)` when the release belongs to another candidate. The candidate's
   configuration names its own admin key, so its hash, and the release, are its own. Before
   scheduling the call, confirm that the release belongs to no other candidate:

   ```shell
   cast call $REGISTRY 'releaseOwner(bytes32)(address)' \
     $(cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)) --rpc-url $RPC
   ```

   The command prints the zero address, or `$CANDIDATE` for a release already approved for it.

   Batch the approval with the record of the release's guest, as
   [Record the release's guest](deploy-and-rollback.md#record-the-releases-guest) describes. Without
   it, no checkpoint that the release signs can be proven in a replay dispute.

   Add the root vouch of the candidate's standby key to the same batch when the key's address is
   known, as step 3 of [Register your standby key](#register-your-standby-key) describes.

10. Confirm that the candidate is eligible:

   ```shell
   cast call $REGISTRY 'isEligible(address)(bool)' $CANDIDATE --rpc-url $RPC
   cast call $STAKING 'votes(address)(uint256)' $CANDIDATE --rpc-url $RPC
   ```

   The first command prints `true` once the release is approved and the candidate's votes reach the
   eligibility share. The second command prints the candidate's votes. The share is of the votes of
   the listed candidates that a close may take by votes.

11. Run a standby, as [Running as a standby](standby.md) describes, so that the candidate is ready
    for a promotion. A candidate that wins an election takes the keys by handover instead, as
    [Take over after an election](#take-over-after-an-election) describes.

**How to tell it is resolved.** Step 10 prints `true`, and the registration names the release that
the timelock approved.

Withdrawing an approval delists the candidate until it moves to another release that is still
approved for it. To keep a candidate off the list, withdraw every release approved for it. A
candidate changes its release without leaving, with steps 2 and 3 of
[Upgrade while you are the operator](#upgrade-while-you-are-the-operator). An election names the
release that the candidacy holds when the epoch closes.

## Withdraw a candidacy

Use this procedure to remove a candidacy and release its bond.

A candidate cannot leave in any of these cases:

- while it is the current operator and no turn names the operator;
- while it is elected and waiting to take effect;
- while a turn names the operator or a drawn turn runs, and the registry's `holdsTurn` names the
  candidate.

`holdsTurn` names a candidate in any of these cases:

- It has held any assignment of the current turn, or of the last drawn turn.
- It owns the release that signed the newest log head, even after it has moved to another release.
  That holds while the head is a v2 head signed since the start of the first turn. After an
  installation, it holds while the head is a v2 head signed since the start of the first turn drawn
  since.
- It may hold the keys that the member of the current turn takes. A member of the turn drawn
  before the current turn may hold them. Once a head latched that earlier turn, or a promotion
  named its member, only that turn's last member counts. While no member of a turn has taken the
  keys, the members of the turns before it count as well, up to seven turns back.
- It is the source of the earliest turn reached in that way. That applies when that turn is the
  first turn, the first turn after an installation, or the turn seven turns back.

Once the timelock has installed an operator after the current turn ended, only a member of the
last drawn turn counts, until that turn starts.

A holder is free from the boundary of the turn after the one whose member took its keys. The
exception is the source of the turn seven turns back, which stays held until a later turn starts or
an installation ends the turns.

1. Deregister from the candidate account.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $REGISTRY 'deregister()' --rpc-url $RPC --account <candidate>
   ```

   The transaction reverts with `OperatorCannotLeave` in the cases above, and with `NotRegistered`
   for an account that has no candidacy.

**How to tell it is resolved.** The transaction succeeds, and the bond is released one staking
cooldown later.

## Register the incumbent before rotation is turned on

Use this procedure before the owner turns rotation on for the first time, and check its release
condition before every later `setRotation(true)`.

An election hands the keys to the winner from the incumbent's registered handover endpoint. The
registry records the handover endpoint and the API hostname of the current operator when an
election is made. The initial operator, which the deployment sets, is not registered until it
registers itself. If it has not registered, the successor finds no endpoint, because
`handoverSource()` is empty, and refuses to start.

**The contracts accept an election that leaves `handoverSource()` empty, and the successor then
cannot start. Do not work around this on a live system. The owner decides how to proceed.**

Registering does not change the release that the registry names for the current operator.

- Until that release moves, it is the release that the deployment named. That is a placeholder until
  [Move the registry to the first release](deploy-and-rollback.md#move-the-registry-to-the-first-release)
  installs the first one.
- The vault names that release once rotation is on.
- If the two releases differ, turning rotation on makes the vault name another release. The running
  trading server's keys then no longer open on a restart, which raises `release_superseded`.

1. Register the initial operator as a candidate, with steps 2 to 10 of
   [Stand for election](#stand-for-election). Use the admin key's own address as the candidate
   account, because the initial operator's candidate identity is its admin key. Register its real
   hostname and handover endpoint, and the release that the vault names now, which the timelock
   approves.

   **Changes the live system.** Each step names the approval it needs.

2. Move the candidacy to that release, with step 3 of
   [Upgrade while you are the operator](#upgrade-while-you-are-the-operator). A move to the release
   that the candidacy already holds keeps its approval.

   **Changes the live system.** The owner must approve this transaction.

3. Confirm that the registry and the vault name the same release:

   ```shell
   cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC
   cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
   ```

   The fourth field of the first command's output, the release, equals the second command's output.

4. Once an election exists, confirm that the registry records the incumbent's endpoint:

   ```shell
   cast call $REGISTRY 'handoverSource()((address,bytes32,string,string))' --rpc-url $RPC
   ```

   The output names the incumbent, its release, its hostname and its handover endpoint.

**How to tell it is resolved.** Step 3 shows the same release twice. This is a precondition of every
`setRotation(true)`, not only the first: `operatorInEffect().release` must equal `currentRelease()`.

An upgrade made while rotation is off moves only the vault's release, so it must also move the
registry's. The candidacy moves to the approved new release with steps 2 and 3 of
[Upgrade while you are the operator](#upgrade-while-you-are-the-operator). An installed operator
that is not registered is moved instead by calling `installOperator` again with the new release.

## Take over after an election

Use this procedure when an election names your candidate as the next operator. The contracts fix the
order of events.

1. Close the epoch once it has ended, if no one else has. Anyone may send this transaction.

   **Changes the live system.** The owner must approve sending it.

   ```shell
   cast send $REGISTRY 'closeEpoch()' --rpc-url $RPC --account <any>
   ```

   `<any>` is any funded keystore. Closing the epoch elects a candidate only when all of these
   hold:

   - rotation is on;
   - the registry names no schedule;
   - no election is pending.

   It then elects the eligible candidate with the most votes, or, on a tie, the one that registered
   earlier. It does so only when that candidate is not the current operator, and when the eligible
   candidates hold the quorum of the votes for listed candidates. The current operator serves no
   minimum term, and it keeps the role on a tie only when it registered first.

   Before the epoch ends, the transaction reverts with `EpochNotEnded(<time>)`.

2. Read the pending election:

   ```shell
   cast call $REGISTRY 'pendingElection()((uint64,address,address,bytes32,bytes32,uint64,bool))' \
     --rpc-url $RPC
   ```

   The output gives the epoch, the candidate, its admin key, its ML-DSA-65 key's id, its release,
   `effectiveAt`, and whether the election is a liveness promotion. The election takes effect after
   the seven-day notice plus the finality margin of one day. When the engine mirrors the election,
   the incumbent's trading server raises `operator_elected`, a Warning. The engine applies your
   admin key pair from `effectiveAt`, and the vault names your release from then.

3. Prepare your trading server's data disk before `effectiveAt`. The disk holds `config.toml`, which
   is the approved release's configuration, byte for byte. In it, `mirrors` under
   `[tee.sealing.handover]` lists your archive mirrors of the incumbent's log.

   The disk holds nothing else: no `new-key` file, no `predecessor` file, and no sealed keys for
   this release in the vault's generation of it. Keep your own secrets in a bundle file on your
   workstation, because nothing comes from the incumbent.

4. After `effectiveAt`, once that block is `finalized`, fold the release change into the vault's
   generation. Anyone may send this transaction. Your trading server waits up to a minute for it,
   and then refuses to start.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $VAULT 'syncRelease()' --rpc-url $RPC --account <any>
   ```

5. Confirm the fold:

   ```shell
   cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
   cast call $VAULT 'releaseGeneration()(uint64)' --rpc-url $RPC
   ```

   The first command prints your release's id, and the generation that the second prints has risen.

6. Start your trading server.

   **Changes the live system.** The owner must approve deploying this release and taking the
   incumbent's keys.

   The trading server holds first, with `secret_missing` raised and only its delivery listener up.
   Deliver your secrets bundle under your admin key, as [Secrets](key-recovery.md#secrets)
   describes, and the trading server goes on.

   The incumbent hands the keys only to the enclave whose standby key your admin key admitted. The
   first start's take is therefore refused. Its console names the standby key and the release, and
   the trading server stops.

   Admit that key, as [Admit your enclave for a take](#admit-your-enclave-for-a-take) describes, and
   start the trading server again. Your secrets are sealed by then, so it does not hold again. Its
   console then shows, in order:

   - that it has no sealed keys and that rotation is on;
   - the incumbent, resolved from the registry, in a line that starts `election handover: `;
   - the incumbent's published log, fetched from its hostname or from your mirrors;
   - the keys, taken from the incumbent's handover endpoint.

   The incumbent checks your quote against the vendor's certificate chain and the vault's named
   release, stops sequencing, and sends the keys and the tail of its log. Your trading server
   confirms, and the incumbent acknowledges and powers off.

7. Confirm the takeover:

   ```shell
   curl -sf $API/v1/markets
   curl -sf $API/v1/operator | jq .operator
   cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   ```

   The first command answers with the markets. From `effectiveAt`, the second prints your admin
   key's address. The `latestSeq()` that the third prints rises over time. The enclave address and
   the signer epoch are unchanged, and the incumbent's VM is off.

**When to escalate.** If the takeover fails, follow
[If the handover does not finish](deploy-and-rollback.md#if-the-handover-does-not-finish), whose
rules are the same, and tell the owner. **Never stop the incumbent while it reports
`handover_unconfirmed`.**

## Handing over to the next operator

Use this procedure when you are the incumbent and `operator_elected`, a Warning, fires because an
election names another operator. Nothing needs stopping. Your task is to stay up and reachable until
the successor has the keys.

1. Confirm that the successor can reach you. Your handover listener, `tee.sealing.handover.listen`,
   must be reachable from the internet at the `handoverEndpoint` you registered, and your API
   hostname must still resolve. Check that your archive is served:

   ```shell
   curl -sf $API/v1/archive/manifest.jsonl | head -1
   ```

   The command prints the first line of the archive's manifest. The successor fetches the published
   log from your hostname or from its mirrors, and the tail segment of the log from the handover.

2. Wait for `effectiveAt`. At `effectiveAt` the vault names the successor's release, and your
   trading server raises `release_superseded`, which is expected. The successor connects and your
   trading server hands over. Your trading server then follows the successor, as a member does
   between its turns, and opens none of its keys again. A restart of it does the same.

3. If the successor has not connected by `effectiveAt`, your trading server raises
   `handover_overdue`, a Critical alert. It still holds the keys and keeps sequencing. Contact the
   successor, and ask it to check the same three things from its side. **Do not stop your trading
   server, because it is the only one that holds the keys.**

4. After the handover, keep your copy of the log and the attestation of your enclave. The log's
   earlier checkpoints verify only against that attestation. Your admin key signs nothing from
   `effectiveAt`.

**How to tell it is resolved.** The successor confirms the handover and your trading server follows
it. When the election is cancelled, because the timelock turned rotation off or a later election
names you again, both `operator_elected` and `handover_overdue` resolve.

**When to escalate.** Tell the owner if `handover_overdue` stays open and the successor cannot
connect.

## Upgrade while you are the operator

Use this procedure to move the operator's trading server to a new release while rotation is on.

While rotation is on, the vault's `setCurrentRelease` reverts with `RotationActive`, because the
vault names the release of the current operator. You upgrade by moving your candidacy to a release
that the timelock has approved for it. The vault names the new release at once, and the running
release hands the keys and the log to the new one, as in an ordinary upgrade. The timelock's delay
still stands between any release and the keys, because only the timelock approves releases.

**A move is one-way.** It withdraws the approval of the release it leaves, so moving back needs a
new approval.

In these steps the running release is `A` and the new release is `B`.

1. Prepare `B`, as [Prepare a release](deploy-and-rollback.md#prepare-a-release) describes. Keep the
   hostname and the handover endpoint you registered. The registry has no call that changes them
   while you are the operator, so `B` serves them once `A` has powered off.

2. Have the timelock approve `B` for your candidacy, as step 9 of
   [Stand for election](#stand-for-election) does, with `B`'s digest and configuration hash.

   **Changes the live system.** The owner must approve this contract call.

3. Move your candidacy to `B`, from the candidate account.

   **Changes the live system.** The owner must approve this transaction. From this transaction on, a
   restart of `A` finds no keys, and `A`'s approval is withdrawn, which the registry reports as
   `ReleaseApprovalChanged(<candidate>, <A's release>, false)`.

   ```shell
   cast send $REGISTRY 'setRelease(bytes,bytes32)' $DIGEST $CONFIG_HASH \
     --rpc-url $RPC --account <candidate>
   ```

   The transaction reverts with one of these errors:

   - `NotRegistered`, when the account has no candidacy;
   - `ReleaseNotApproved(<release>)`, when the approval in step 2 has not executed;
   - `ReleaseUnchanged`, when the candidate already holds the release;
   - `ElectionPending`, when an election or promotion that replaces you, or names you, waits to take
     effect. Upgrade after it takes effect, or let the successor run its own release;
   - `CandidateCapReached`, when your candidacy was delisted and the list is full. The operator in
     effect may take one place beyond the cap, and after an installation the operator that the
     installation replaced may hold that place. The timelock frees a place by withdrawing an
     approval or by raising the cap.

4. Confirm that the registry and the vault name `B`:

   ```shell
   cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC
   cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
   cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)
   ```

   The fourth field of the first output, the release, and the second output both equal the third
   output.

5. Fold the change into the vault's generation. Anyone may send this transaction. `B` reads the fold
   at finality, waits up to a minute for it, and then refuses to start. `A` hands over no keys until
   the fold lands.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $VAULT 'syncRelease()' --rpc-url $RPC --account <any>
   ```

6. Once the block that holds the fold is final, confirm the fold at finality:

   ```shell
   cast call $VAULT 'syncedRelease()(bytes32)' --block finalized --rpc-url $RPC
   cast call $VAULT 'currentRelease()(bytes32)' --block finalized --rpc-url $RPC
   cast call $VAULT 'releaseGeneration()(uint64)' --block finalized --rpc-url $RPC
   ```

   The first two outputs are equal, and the generation has risen by one. **Do not start `B` on a
   reading of the latest block. `B` checks at finality, and refuses to start if the block that holds
   the fold is not yet final.** Once that block is `finalized`, `A` raises `release_superseded`, a
   Critical alert, and keeps sequencing. The page is expected.

7. Start `B` with a `predecessor` file, as steps 3 to 7 of
   [Upgrade to a new release](deploy-and-rollback.md#upgrade-to-a-new-release) describe.

   **Changes the live system.** The owner must approve deploying `B`.

   **Do not start `B` without the `predecessor` file. With no sealed keys and no flag, a trading
   server takes the keys from the operator that the last election replaced, which `handoverSource()`
   names, not from `A`.**

8. At step 4 of that procedure, admit `B`'s enclave with your admin key, not the operator key in the
   deployment's configuration, as [Admit your enclave for a take](#admit-your-enclave-for-a-take)
   describes. `A` hands `B` the keys only once the admission is in `B`'s sealing directory. With
   rotation on, `A` moves no secrets, so deliver `B`'s yourself first.

   **Changes the live system.** The owner must approve placing the admission.

**How to tell it is resolved.** `B` holds the keys and sequences. The enclave address, the signer
epoch and `$PIN` carry over from `A`.

To roll back before `B` takes the keys, have the timelock approve `A` again, as step 2 does for `B`.
Then move the candidacy back to `A` with steps 3 to 6, and make `A` safe to restart again, as
[Roll back](deploy-and-rollback.md#roll-back) describes.

A candidate that is not the operator moves its release in the same way, with steps 2 and 3. The move
has no effect on the vault.

An operator that the timelock installed, as
[When no standby qualifies](standby.md#when-no-standby-qualifies) describes, upgrades in the same
way once it is a registered candidate. It registers first, as
[Stand for election](#stand-for-election) describes, because `setRelease` reverts with
`NotRegistered` for an operator with no candidacy.

- Until the installed operator's first move, the registry names the release that the installation
  named. That first move withdraws the approval of both that release and the candidacy's release.
- Releases that the timelock approved for the candidacy before the installation stay approved.
  Withdraw any that the operator should not move to.
- The installation changes no candidacy. The operator that it replaced keeps its release, its
  approvals and its listing, and that operator's moves no longer reach the vault.

## Admit your enclave for a take

Use this procedure when your trading server takes the keys and the schedule does not list a standby
key that it holds as your promotable key. That is the case:

- after an election, and in an upgrade while you are the operator;
- for a member's take before your first standby key registration lands;
- after a `setRelease` voids your key, and after a promotion consumes it.

The holder of the keys hands them only to an enclave that signs its request with its standby key.
It takes that key as yours only when the schedule lists it as your promotable key, or when an
admission that your admin key signed names it for your release. An enclave of your release on
another host holds another key, so it takes nothing.

1. Read your enclave's standby key and release from its console. At each take, the trading server
   logs `this enclave signs its handover requests with its standby key`, with the fields `key`,
   `pq_key_id`, `release` and `admitted`. `pq_key_id` is the id of the standby key's ML-DSA-65 key.
   A take that the holder refuses for want of an admission names the key, the release and the file
   to write as well.

2. Sign the admission on your workstation, with your admin key, for the chain and vault that your
   trading server's configuration names. The command signs offline and calls nothing.

   ```shell
   engine admin --config config.toml --key-file <admin key file> sign-admission \
     --release <release> --key <standby key> --pq-key-id <pq_key_id> --out handover-admission.json
   ```

   With the admin key on a Ledger, replace `--key-file <admin key file>` with `--ledger`. The
   command prints the address that signed and the ML-DSA-65 key it names. Confirm that the address
   is your admin key's.

   The admission names both halves of the standby key, so a holder takes it only with that ML-DSA-65
   key. The one exception is the upgrade into the release that brings in hybrid member messages,
   whose holder still runs the earlier release and reads only an admission without `pq_key_id`. For
   that take alone, sign the admission with the earlier release's `engine admin`, which writes that
   form, as [Know before you start](deploy-and-rollback.md#know-before-you-start) describes.

   The holder also requires your own ML-DSA-65 signature on the admission.

   - Your admin key is a turn's, or the operator's that the registry names. In protocol version V111
     and later, the registry names your ML-DSA-65 key's id beside it. A holder that follows the
     registry therefore accepts an admission by that key only with both halves.
   - So does a holder whose log records your admin key as its operator with your ML-DSA-65 key's id,
     as in an upgrade while rotation is off.

   Add `--pq-key-file <your ML-DSA-65 key file>` before `sign-admission`, as
   [The operator's ML-DSA-65 key](operator-pq-key.md) describes. The command then signs with both
   halves, and prints your ML-DSA-65 key's id after the address.

3. Copy `handover-admission.json` into the trading server's `[tee.sealing]` directory.

   **Changes the live system.** The owner must approve placing the admission, because it lets that
   enclave take the keys.

4. Let the take read it. A member reads the file at its next attempt. A trading server that is
   holding with `secret_missing` asks for the secrets again within 30 seconds, and then takes the
   keys. A trading server that stopped after a refused take reads the file when you start it again.

**How to tell it is resolved.** The console's line shows `admitted=true`, and the take goes on.

An admission names one enclave's key for one release. A new release, or a host that deleted the
sealed standby key, makes the enclave sign with a new key, which needs a new admission. Once the
schedule lists a promotable standby key for your candidacy, only that key takes your turns, and no
admission counts.

**An admission stays good for its key and release, and nothing revokes it.** You may return to a
release whose admitted enclave ran on a host that you have left. Before you do, change the release's
configuration, which makes a new release that no earlier admission names.

## Daily turns

Use this section when you are a member of a rotation set, or when one of the alerts below fires on a
member's trading server.

| Alert | Where to go |
| --- | --- |
| `release_superseded` at a turn's boundary | [After your turn](#after-your-turn) |
| `handover_tip_not_on_log` or `handover_tail_lagged` | [If the take is refused](#if-the-take-is-refused) |
| `standby_follow_failed`, `operator_log_rollback`, `replica_diverged`, `copy_tail_unaccepted` or `member_follow_blocked` | [Between your turns](#between-your-turns) |
| `log_check_pending`, `log_check_unattributable` or `log_check_unavailable` | [Withdrawals and the log check](#withdrawals-and-the-log-check) |
| `turn_refused` | [A turn the engine refused](#a-turn-the-engine-refused) |

With a schedule named, each election close made while rotation is on adopts every eligible candidate
as the rotation set, weighted by its delegated stake. The set takes effect seven days plus the
finality margin after the close. Each close's set waits out its own notice, however many sets are
waiting.

- **The quorum** counts only the votes of eligible candidates that hold a promotable standby key.
  Those are the candidates that the set adopts by their votes. The quorum counts them as a share of
  the votes for every listed candidate.
- **Votes for a listed candidate without a promotable key** therefore count towards the quorum's
  total. They are no part of the votes that any eligibility share is of.
- **A member between standby keys** at a close, as while it moves to a new release, keeps its place
  for that close. It also keeps its place for any close within one epoch length after it.
- **Register the new release's standby key within an epoch.** Otherwise the next close that reaches
  the quorum leaves the member out. Each key registered starts that epoch afresh for the next move.
- **Without a quorum,** the latest set stands, less three kinds of member. They are those no longer
  listed under the admin key that the set adopted, those whose self-bond is under the minimum, and
  those with no votes.

  Such a close adopts no one by votes, so it measures no member against the votes of others. Each
  member carried over is weighted by no more than its votes at the close.

Turns are a day long. Turn `n` starts at its boundary, 22:30 UTC on day `n` of the Unix epoch. A
production trading server refuses a schedule whose `turnLength()` is anything other than 86400
seconds, and raises `custody_chain_inconsistent`. Shorter turns exist only in development builds
with the `short-turns` feature, which a production build refuses to compile.

### Draw a turn

Use this procedure as soon as a turn's draw deadline passes, which is a day before its boundary.
Anyone may draw a turn, from the deadline until the boundary. Draw it early, so that the engine
mirrors it well before its boundary. **A turn that is not drawn by its boundary is never drawn, and
the member before it stays named.**

1. Confirm the turn length:

   ```shell
   cast call $SCHEDULE 'turnLength()(uint64)' --rpc-url $RPC
   ```

   The command prints `86400`.

2. Draw the turn.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $SCHEDULE 'draw(uint64)' <turn> --rpc-url $RPC --account <any>
   ```

   `<turn>` is the turn's number, `n`.

3. If the turn has no relayed seed, send the draw again from a later block. The seed receiver must
   first fix the Arbitrum block whose hash seeds the turn, and the members' trading servers do that
   within seconds of the deadline. Until then, a draw only moves that fix on, and draws no one. **A
   block left unrecorded for 256 blocks, about a minute, is never recorded, and the turn can then
   never be drawn.**

4. Read the drawn turn:

   ```shell
   cast call $SCHEDULE \
     'turnOf(uint64)((address,uint16,uint8,uint32,uint64,uint64,bytes32,address))' <turn> \
     --rpc-url $RPC
   ```

   The output names the turn's member, its position, the reason it was named, its rotation set, its
   generation, the turn before it, its seed, and its source. You take the keys from the registered
   handover endpoint of the member of the turn before yours.

**How to tell it is resolved.** Step 4 names a member for the turn.

### Prepare a member

Use this procedure before rotation is turned on, and before each turn that you hold.

1. Upgrade every candidate in the rotation set before the timelock turns rotation on, with
   [Upgrade while you are the operator](#upgrade-while-you-are-the-operator). Every member must run
   the release that hands over only the tail of the log.

   Each request for the keys names the newest protocol version that the successor's build reads,
   which an older incumbent does not read. A member on this release therefore takes no turn from an
   older incumbent, neither the tail nor the whole log.

   **Changes the live system.** Each move names the approval it needs.

   The release that brings in hybrid TLS goes to the current operator first. Trading servers on it
   accept only the X25519MLKEM768 key exchange from each other. A member on it therefore cannot
   follow an operator on an earlier release. A member on an earlier release still follows an
   operator on it.
   - The timelock first approves the new release for every candidacy in the set in one batch, at
     least its delay before the current operator upgrades. Without that, a member cannot move its
     candidacy before the next turn boundary.
   - The current operator upgrades with
     [Upgrade while you are the operator](#upgrade-while-you-are-the-operator), its trading server running
     until the new release takes the keys.
   - Every other member then upgrades, before the next turn boundary while turns run. The move voids
     its standby key. Register the new one, as
     [Register your standby key](#register-your-standby-key) describes, and until that lands, admit
     the new enclave for its next take, as
     [Admit your enclave for a take](#admit-your-enclave-for-a-take) describes.
   - Move your `engine admin` and `engine ct-watch` to it after that, and keep the previous
     release's binaries for a rollback, which runs in the reverse order, as
     [Know before you start](deploy-and-rollback.md#know-before-you-start) describes.

2. Configure your trading server with all of these:

   - `operator.rotation_enabled = true`;
   - `[log_heads]`, without which the trading server refuses to start;
   - `[tee.sealing]`, with a handover listener;
   - `custody.evm.staking.registry.schedule`, naming the schedule.

   **Leave `[snapshots]` unset on every rotation-set member, and set `[daily_snapshots]`.**

   - A member that took the tail with `[snapshots]` configured does not start from its replica. It
     recovers from disk, waits for checkpoint finality, and may replay the whole log inside the
     switch.
   - A start from a recovery cache past the verified head also cannot say who sequenced the range,
     and raises `log_check_unattributable`.
   - A start from a daily snapshot can say, since the snapshot carries the log's turn records.
   - `[daily_snapshots]` is what every start and every replica build goes on from. No start
     therefore replays the whole log once the first snapshot is written.

3. Start the trading server with no key flag, and keep it running between your turns.

   **Changes the live system.** The owner must approve the deployment.

**How to tell it is resolved.** The trading server follows the current operator, as
[Between your turns](#between-your-turns) describes.

### Between your turns

While a turn names another member, your trading server follows the current operator. That is the
candidate that the registry names, reached at `https://` and its registered API hostname. Every
frame is verified against the vault's signer at the latest block. Your trading server does all of
these:

- It keeps a copy of the log, with a live replica that it builds when it starts following. With
  `[daily_snapshots]`, it builds the replica from the newest signed daily snapshot that it holds or
  that the operator's archive lists, as `docs/security-model.md` describes.
  - It reads only the log after the snapshot. The segments before the snapshot need not be on the
    host.
  - It derives the financing rows before the snapshot on a thread of its own. It continues the
    dashboard record that the snapshot carries, and serves marks history from the snapshot on.
  - It starts from a snapshot from before the turns of the member in office, so that its own log
    check at its first take covers them.
  - That check counts only for a range after the snapshot. It answers another member's log-check
    question only for a range that starts after the snapshot.
  - A snapshot that it cannot start from raises `snapshot_start_refused`. It then replays the whole
    copy instead, which needs every segment of the log on the host.
- It resolves the operator again at each boundary, and after a failed stint: a second later, then
  twice as long each time, up to a stint.
- From a minute before its own turn's boundary, it holds its keyless venue connections, such as
  Coinbase's and Kraken's, open beside the incumbent's. Their quotes are held back until it takes
  the turn, so it sends fresh quotes from its first instruction.
- A connection that carries a key opens only when the turn starts (`warm = false`, the default for
  such a connection). A vendor allows one live connection per account. The launch operators share
  one account for each of Massive and Alpaca.
- The incumbent closes its connections before it hands over, so that the successor's connection is
  accepted. The markets that those vendors price have no price for a few seconds at each daily
  handover, until their first quotes arrive.
- It pins the latest posted log head as its replica passes that head.
- With `[availability]`, it answers availability challenges from its copy, from its own
  `availability.relayer`. It waits until a third of the deadline has passed. It then publishes the
  range only while the range is still unpublished, as
  [Availability challenges](feed-and-custody-failures.md#availability-challenges) describes. Keep
  that relayer funded between turns too.
- It quotes its standby key's attestation afresh, with fresh vendor collateral. It does so 15
  minutes before each turn boundary, and a day before the collateral's revocation list lapses. It
  serves the newest quote on its handover endpoint once the quote verifies.
- It starts no refresh within 5 minutes of a boundary, where it may be taking its own turn. Its take
  reuses that quote's collateral.
- It keeps the newest quote beside its sealed standby key, as `standby-attestation.json` in the
  sealing directory. After a restart or its own turn, it therefore serves the quote from its first
  answer.
- The current operator accepts its statuses on both halves of the standby key once it verifies one.
  Until then, it accepts them on the ECDSA half alone, under `standby_key_unattested` on the
  operator's side.
- A quote that fails, or does not verify, is logged on this server and tried again 5 minutes later.
  The last good quote is still served.

These alerts page what it finds. Each pages once per episode, and each resolves once the step works
again.

| Alert | What it means | What to do |
| --- | --- | --- |
| `standby_follow_failed` | The trading server could not follow the operator's stream. It resolves the current operator again before its next stint, and pages only once five minutes have passed since the current turn began, the time that turn's member has to take the keys and come up. | Check that the current operator is reachable at its registered hostname. If the alert persists, follow [Run the standby](standby.md#run-the-standby). |
| `operator_log_rollback` | The operator's log no longer holds entries that your copy holds, or the latest posted log head names another history than your copy holds at that seq. | Keep your copy, and tell the owner. |
| `replica_diverged` | An entry that the current operator sealed does not replay on your replica. Your copy does not take it, and the trading server rebuilds the replica and retries each poll. | Check the operator's published log with `engine replay`. |
| `copy_tail_unaccepted` | Your copy held instructions after its last checkpoint that no accepted key sealed. The alert's `seq` names the first, and its `key` names the key that sealed it, or `none`. The trading server copied them to `<log_dir>.unaccepted-<seq>` and cut the copy back to its last checkpoint, and the operator's stream refills it. | Keep the set-aside files for the owner. If `key` is a key whose promotion a reorganisation removed, the tail is an orphaned promotion's, and the promoted trading server raises `promotion_reorged`. Otherwise, an archive mirror that served your copy, or your host, forged it. |
| `member_follow_blocked` | One step of following has failed two polls in a row. The alert's `step` names it. | Check that step's source, as the list below describes. |

The steps that `member_follow_blocked` names, and the source to check for each, are these:

- `read_turn` reads the turn at trusted time. Check the custody RPC providers, the vault, the
  schedule and the Roughtime servers.
- `resolve_operator` resolves the current operator. Check the registry's hostname for the
  operator.
- `open_copy` opens the copy and replays it into the replica, checking every seal. Check the copy's
  disk with `engine replay --every-seal --log`. Plain `engine replay` checks in full only the first
  and last seal of each run.

  The error may say that an instruction a checkpoint covers carries no seal by an accepted signer.
  An archive mirror or your host then altered the copy, which `engine replay` accepts. Move the copy
  aside so that the trading server rebuilds it from the archive, or leave it for your turn's
  whole-log take.
- `read_posted_head` reads the latest posted log head. Check the `LogHeads` reads.
- `pin_posted_head` pins a posted head that the replica passed without keeping. It needs a later
  posted head.

**Your next turn may not be taken until a blocked step works again.**

### What happens at the boundary

This section describes what your trading server does by itself when your turn starts. You do not
need to act unless an alert fires.

A following trading server whose turn is next stops following at the boundary, by its trusted time,
not at the end of a stint. Before it connects to the incumbent, it reads all of these and takes its
trusted time sample:

- the vault, the schedule and the signers;
- the checkpoint anchor at the vault's finalised checkpoint. The incumbent's checkpoint that is
  still in flight is in its copy, and it resumes that checkpoint as outstanding;
- the MONKEY budget and the latest posted log head.

One short stint then brings its copy up to date. It asks the incumbent for the keys and only for the
entries past its copy's tip, takes them onto its copy and its replica, and starts sequencing from
the replica. It neither replays the log nor reads the chain or samples time in between. The switch
therefore costs the incumbent's final checkpoint, the transfer of the tail and the trading server's
start. `engine_full_replays` does not change across the switch.

A copy may be out of date when your turn comes, as after a restart. Before its first take, it then
follows the incumbent until it is within 4,096 commands of the incumbent's head, for at most ten
stints.

A trading server started at the boundary with no copy takes a trusted time sample, and reads the
turn from the finalised schedule. It then connects to the incumbent's handover endpoint, and
receives the keys and the log's tail. Neither side waits for chain finality after the boundary.

The member of the turn before yours may never have taken that turn. Your trading server then tries
each earlier turn's latest member and source in turn, a week back at most. It then tries the members
that those turns' skips passed over. The operator that still holds the keys hands them over.

That includes an incumbent that stopped for an earlier member whose transfer never confirmed, and
that reports `handover_unconfirmed`. Such an incumbent admits you when the set that your turn was
drawn from names your candidate and key with seven days' notice by your boundary. The seven days run
from the first of the unbroken run of sets that named them.

Your trading server's first command in the turn is `TurnTaken`, which starts your time in office
for the operator's share.

- **A turn that you hold again the next day** needs no handover. Your trading server logs
  `TurnTaken` for it at the boundary.
- **A turn that names you after a turn whose member never took it** needs no handover either, while
  your trading server still holds the keys. The schedule gives that turn a new generation. Your
  trading server seals the keys in it before it logs `TurnTaken`, so that a restart opens them.

Once a successor confirms, the incumbent's trading server goes back to following, and follows its
successor.

### If the take is refused

Use this procedure when `handover_tip_not_on_log` or `handover_tail_lagged` fires on a member taking
its turn. The alert names the `turn`.

An incumbent that does not find your copy's tip on its log refuses before it stops, and keeps the
keys and sequencing:

- `handover_tip_not_on_log`, a Critical alert, means that your copy diverged from the operator's
  log. The incumbent's log holds another history at that seq, or no entry that far.
- `handover_tail_lagged`, a Warning, means that your copy's tip is older than the 65,536 prefixes
  the incumbent retains, or that the tail is over its bound. The alert's `cause` says which. Your
  trading server catches up and retries.

After three refusals, your trading server sets its copy aside as `<log dir>.aside`, replacing any
earlier one. It then takes the whole log, as a trading server with no copy does, because the copy's
segment files are its own writer's, not the holder's. An election that names your trading server, or
a turn whose copy does not open, takes the whole log in the same way.

Other failures of a take are retried for five minutes before the trading server does the same. They
include the chain reads or the trusted time sample before it connects, and no source answering. A
passing RPC or Roughtime outage therefore does not cost the tail.

1. For `handover_tip_not_on_log`, compare the copy set aside in `<log dir>.aside` with the
   incumbent's published log at the tip. **A divergence is a fork on the signing key.** Tell the
   owner.

2. For `handover_tail_lagged`, check your trading server's follow stints, which
   `standby_follow_failed` reports, and its host's load. Your copy fell behind while following.

3. If no earlier member or source hands over the keys, start your trading server with
   `--predecessor <host:port>`. `<host:port>` is the handover endpoint of the operator that holds
   the keys.

   On the enclave image, write `<host:port>` to a file named `predecessor` on the data disk before
   you boot the VM, as [Upgrade to a new release](deploy-and-rollback.md#upgrade-to-a-new-release)
   describes. The image passes the file's contents as `--predecessor`.

   **Changes the live system.** The owner must approve this start.

**How to tell it is resolved.** Your trading server logs `TurnTaken` and sequences.

**When to escalate.** Tell the owner about every `handover_tip_not_on_log`, with the set-aside copy
kept.

### After your turn

Your key stops signing at the next boundary, and you earn nothing past it, even if your trading
server keeps sequencing because no successor came. The next member's trading server takes the keys
from yours at the boundary. `release_superseded` pages only if the member has not taken them 15
minutes after the boundary. Hand over as
[Handing over to the next operator](#handing-over-to-the-next-operator) describes.

Once a successor confirms, your trading server follows it, and never takes back the generation it
handed over, even when a later trusted time sample falls just before the boundary.

### Withdrawals and the log check

Use this section when `log_check_pending`, `log_check_unattributable` or `log_check_unavailable`
fires.

While the current turn's set names two or more members, the operator's trading server signs a
withdrawal only once a check has verified the log through the withdrawal's approval.

- **While you hold a turn,** your trading server asks for a check whenever a checkpoint that it
  writes covers an approval waiting past the last verified head. An approval therefore waits for the
  check of a checkpoint that covers it: the latest written when its check comes due.
- **A turn with no withdrawals** asks for no check past its boundary's.
- **A one-member set needs no check,** and neither does a log whose turns an installation has ended.
  Turning rotation off leaves the drawn turns, and the check, in place until that installation.

The check comes at these points:

- **At a handover,** the successor's start is the check, because its replica verified the log
  through the checkpoint that it was handed.
- **Your own upgrade's start is no check,** because your member sequenced the range. The approvals
  it holds wait for the next check, as they would have without the upgrade.
- **At a boundary that you hold on through,** your trading server writes a checkpoint after its
  `TurnTaken`.
- **Within your turn,** it uses the latest checkpoint written once one covers the earliest approval
  waiting past the last check. It keeps that checkpoint until a member verifies it.
- **At a boundary and within your turn alike,** it asks the members of the turn's order, first
  to last, for an attested verification of that checkpoint. Your enclave signs each question.
- **It skips** your own candidate, and members with no handover endpoint. It also skips members that
  sequenced part of the range since the last check under any release, or that run a release that
  did.
- **It asks again every minute,** and `log_check_pending` pages after 30 minutes without a
  verification.

Between your turns, your trading server answers those questions on your registered handover
endpoint, from the checkpoints its replica verified. It answers only when the enclave that signed
the checkpoint also signed the question. **Keep your handover endpoint reachable from every member's
trading server, not only from the next turn's member.**

The verified head is sealed with the keys, and an upgrade carries it to the new release. A start
that finds that its log does not hold the sealed head asks for the check again.

**Before rotation is turned on, every member must run a release that has the log check and that
names the releases that hand the keys on.** Keys that carry a verified head, or those releases, do
not open on an older release. Once an installation has ended the turns, the keys carry neither, as
[Know before you start](deploy-and-rollback.md#know-before-you-start) describes.

1. For `log_check_pending`, check two things for each member that may answer. Check that it
   follows the operator, with no `standby_follow_failed` or `member_follow_blocked` open. Check that
   its registered handover endpoint is reachable from the operator's trading server. A member
   answers only once its replica has verified the checkpoint that the question names.
2. For `log_check_unattributable`, restart the trading server without `[snapshots]`, so that it
   starts from a daily snapshot, which carries the log's turn records, or replays the whole log.

   **Changes the live system.** The owner must approve the restart.

3. For `log_check_unavailable`, restart the trading server with both `operator.rotation_enabled` and
   `[tee.sealing]` set, as [Prepare a member](#prepare-a-member) describes.

   **Changes the live system.** The owner must approve the restart.

**How to tell it is resolved.** The alert resolves once a member verifies the log, or once the check
is no longer due, and the waiting withdrawals are signed.

### A turn the engine refused

Use this section when `turn_refused` fires. It means that no rotation set mirrored at least seven
days earlier names your candidate with your key, so the current key stays for that turn. The seven
days run from the first of the unbroken run of mirrored sets that named your candidate with that
key. A set mirrored late that names you unchanged therefore keeps your notice. A new key, or a
return after a set that dropped you, waits seven days again.

**How to tell it is resolved.** The message gives the reason. A turn mirrored after it ended clears
with the next turn. A new or changed key clears for turns that apply seven days after the set that
names it was mirrored.

### Before a new protocol version

A trading server activates its build's newest protocol version when it boots, and a build that
predates a version cannot read a log that activated it. **Move every candidate in the rotation sets
to a release that implements the version before any member boots one.** Otherwise the next member on
an older release cannot take the keys and the log. An incumbent refuses, before it stops, a
successor whose build reads only versions older than its log runs, and keeps the keys.

### Rotation off and failed operators

Turning rotation off stops draws. The turns already drawn stand, and the last member stays named
until the timelock installs an operator once those turns end.

A failed operator is replaced within minutes, as [Minute-scale liveness](#minute-scale-liveness)
describes. The registry's own `promote()` reverts while a schedule is named.

Once the turn's order is exhausted, the governance fallback applies, as
[When no standby qualifies](standby.md#when-no-standby-qualifies) describes. Rotation is turned off.
Once the drawn turns end, one batch installs an operator and then names its release.

## Minute-scale liveness

Use this section when you configure a member's liveness caller or standby key, or when an alert in
the table below fires. While a turn names the operator, the log head that the operator's enclave
posts is its heartbeat. A member whose operator misses the heartbeat is promoted at once.

| Alert | Where to go |
| --- | --- |
| `liveness_start_refused`, `liveness_unconfirmed` or `liveness_fenced` | [What the operator's trading server does](#what-the-operators-trading-server-does) |
| `liveness_caller_unfunded` | [Configure the liveness caller](#configure-the-liveness-caller) |
| `liveness_key_holder_unknown` | [An unowned release](#an-unowned-release) |
| `standby_unregistered` | [Register your standby key](#register-your-standby-key) |
| `standby_certificates_unreadable` | [Your standby key's certificate](#your-standby-keys-certificate) |
| `promotion_start_refused` or `promotion_reorged` | [A promotion](#a-promotion) |
| `superseded_tail_set_aside` | [A replaced operator coming back](#a-replaced-operator-coming-back) |

### What the operator's trading server does

The operator's trading server posts an `engine.log-head.v2` head through the relayer of
`[log_heads]`, normally twice per `heartbeatInterval`. It posts less often only in two cases:

- A slow chain read or send delays the next post until the read or send has finished.
- A head that the relayer's endpoint accepts but that never lands holds the posts after it. It holds
  them for up to one and a half intervals, until a new head replaces it at its nonce. The members'
  callers relay the heads that the trading server signs meanwhile, as
  [Configure the liveness caller](#configure-the-liveness-caller) describes.

The interval is the schedule's `liveness()`, 140 seconds at launch. **The `[log_heads]` relayer
must hold enough for two posts per interval.**

With another member in the turn's set, the trading server signs a head or a checkpoint only at a seq
that another member's enclave confirmed holding. It therefore sequences only while a member follows
it.

- Before it sequences after any start, it asks the other members for their copies.
  `liveness_start_refused` names a member that holds more than its log. The copy that the members
  hold is the history.
- It stops taking commands while its log runs more than one interval past the newest confirmation,
  and raises `liveness_unconfirmed`.
- A checkpoint at its regular pace stops commands for at most 250 ms while it waits for a member to
  confirm its seq, and is skipped if none does. After 30 seconds of skipped checkpoints, the next
  one waits however long a member takes, and the trading server raises `checkpoint_deferred`.
- Through a benchmark-sync hold or a trusted-time halt, it posts held heads at the newest seq that a
  member confirmed, so no promotion follows. Each held head names a recent block. The chain rejects
  a held head when a member's witness landed after that block. The trading server then signs the
  same head again with a newer block, and posts it about a second later, at most three times.
- It stops by its own clock 15 seconds before the earliest block time at which a promotion could
  pass, and raises `liveness_fenced`. It resumes on the first read that moves that time on.

A guardian's retirement of the signer ends no run. The heads stop landing, however, so while a turn
names the operator, the trading server fences about `heartbeatMisses` intervals later, until the
timelock installs a signer.

`GET /v1/operator` names the operator's `enclave` and the vault's `signer` epoch and key. A client
accepts an answer only while they match.

### Configure the liveness caller

Use this procedure for every member, and when `liveness_caller_unfunded` fires.

Between its turns, every member's trading server follows the operator, syncing its copy every 200
milliseconds. It answers on its registered handover endpoint with its copy's status, signed by its
standby key, with the copy's latest entries, and with vouches for other candidates' standby keys.

With `[liveness]`, the trading server also does all of these from the caller account:

- It witnesses each slot.
- It skips a turn once `skipDueAt()` passes, and promotes once `promotionDueAt()` passes. Before a
  promotion it sends `LogHeads.verifyHead` with the newest head's ML-DSA signature, about 1.7
  million gas, unless that head is verified already, so the promotion starts from the newest head.
  If the chain refuses that signature, or the call fails for a heartbeat interval, the promotion
  starts from the epoch's verified head, which can be older.
- It relays the operator's signed heads from its stream when the chain's head is older than five
  sixths of an interval. The operator's own heads are due every half interval. The caller therefore
  relays a head only when the operator's posts fail or are slow to land.
- A head that the stream brings after that point is relayed at once, with a read of its own, rather
  than at the caller's next read.
- A relayed head carries the head's ML-DSA signature. A relayed head that latches an assignment has
  the signature verified on chain, at about 1.6 million gas more.
- It records a head on chain as one that its copy has seen only after a check. The head's ML-DSA
  signature, read from the head's log, must verify under the operator's trading server's ML-DSA key.
  A head whose signature fails raises `log_head_pq_invalid`; a check that cannot read for two polls
  in a row raises `liveness_head_unchecked`.
- For the trading server's whole life, whether following or holding a turn, it fixes the fallback of
  a turn whose draw deadline passed with no relayed seed. The fix is `SeedReceiver.fixFallback`,
  sent as two calls 5 seconds apart, and lets the turn be drawn for the rest of its window.

The reads run at these intervals:

- **The caller** reads the chain four times a heartbeat interval, every 35 seconds at the launch
  interval of 140 seconds. While it knows no interval, as before a schedule is named, it reads every
  `liveness.read_interval`, 15 seconds by default.
- **The operator's trading server** reads the chain for the liveness rule at the same cadence. It
  asks the members for their copies every second.
- **The fallback fixer** reads the seed receiver every `liveness.fallback_interval`, 30 seconds by
  default and at most that in a production build. It reads every 5 seconds once anyone has fixed a
  turn's block, so that it records the block's hash within the 256 blocks that it can.

The RPC budget in [feed-and-custody-failures.md](feed-and-custody-failures.md#rpc-budget) counts what
these reads cost.

1. Add the section to the configuration:

   ```toml
   [liveness]
   caller = "0x..."        # an account the checkpoint endpoint signs for, apart from every relayer
   min_balance = "0.01"
   read_interval = "15s"      # optional; the default, while no heartbeat interval is known
   fallback_interval = "30s"  # optional; the default
   ```

   `caller` is an account that the checkpoint endpoint signs for. It must differ from the checkpoint
   relayer, the log-head relayer and the seed relayer.

2. Fund `liveness.caller` with enough for a few promotions and latching relays, each about
   1.7 million gas, beside its witnesses.

   **Changes the live system.** The owner must approve the transfer.

**How to tell it is resolved.** `liveness_caller_unfunded` pages while the caller holds less than
`liveness.min_balance`, whether the trading server is following or holding a turn, and after a
liveness call fails for lack of funds. It resolves once the balance is back above the minimum and,
after such a failure, once a call has gone out since.

### Your standby key's certificate

With `[api.tls.acme]`, your trading server keeps a public certificate for its standby key's TLS key
while it follows. Its API listener on `node.listen` answers the certificate authority's TLS-ALPN-01
validation of your hostname while it follows. **Forward port 443 to the trading server on a
following member, as on the operator.**

The certificate is sealed apart from your turn's certificate, in `*standby-certificates.json` in the
sealing directory, and is renewed as the API's certificate is. `certificate_pending` and
`certificate_expiring` page for it while you follow. A promotion serves the certificate from its
first answer, so browsers and the other members, which verify the operator against public roots,
follow the promoted member at once.

When `standby_certificates_unreadable` fires, the sealed standby certificate file does not open. The
host altered it, or gave the trading server another release's file. The member stays promotable but
obtains no certificate for its standby key, so a promotion serves the self-signed certificate until
the certificate authority issues one.

1. Delete the `*standby-certificates.json` file in the sealing directory.
2. Restart the member.

   **Changes the live system.** The owner must approve the restart.

### Register your standby key

Use this procedure when `standby_unregistered` fires, and before the timelock turns rotation on.

Your enclave seals a standby key for its release. A standby key is a pair: an address and an
ML-DSA-65 key.

- **The vouch.** The enclave asks the current operator's API, `POST /v1/standby/vouch`, and then
  each member, to vouch for that pair. The voucher signs with both halves of its own pair. It signs
  over a digest that names your key's ML-DSA-65 key and the code hashes of that key's expanded blob,
  so the vouch registers no other pairing.
- **The registration.** The schedule accepts the registration only from your candidate account,
  which the trading server does not hold. Once the key is vouched for, the trading server writes
  `standby-registration.json` in the sealing directory, and pages `standby_unregistered` naming it.
- **A promoted operator** raises the alert too, for the replacement key that it seals, because the
  promotion consumed the last key.

The registration stores the ML-DSA-65 key's blob in the key store that the vault's verifier reads,
so a promotion only installs the pair.

**The call takes about 21.2M gas of execution: about 19.3M to expand and store the blob, once per
key, and about 1.6M for the vouch's ML-DSA-65 check. Let the chain estimate its gas limit, as
`cast send` does when no limit is given. Never send it with a lower limit, and keep the gas for it
in the candidate account.**

- On Arbitrum, the estimate also covers the call's L1 data, about 5.5 KB of key and signature. At
  0.02 gwei, the call costs about 0.0005 ETH.
- The call checks both halves of the vouch before it stores the blob, so a refused vouch costs
  little. A registration that reverts stores nothing.
- A key that a separate, successful
  `cast send $PQ_KEY_STORE 'deploy(bytes)' <ML-DSA-65 public key>` stored already costs the
  registration only its check.

**Send the registration before the vouch expires, 30 minutes after it was made.** The trading server
asks for a new vouch 10 minutes before the expiry.

1. Send the registration from the candidate account.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $SCHEDULE "$(jq -r .calldata standby-registration.json)" \
     --rpc-url $RPC --account <candidate>
   ```

   The call is `registerStandby(address,bytes,bytes32[2],uint64,uint64,bytes,bytes)`. Its arguments
   are the key's address, its ML-DSA-65 public key and the code hashes of that key's two blob
   halves. They are also the vouch's nonce and expiry, and the vouch's ECDSA and ML-DSA-65 halves.

   The file names the key's address in `key`, and its ML-DSA-65 key's id in `pq_key_id`. A call that
   reverts with `BlobMismatch` names hashes that the key store does not record for the key, which no
   vouching enclave signs. Report it as a fault.

2. Confirm that the key is promotable, and that the schedule records its ML-DSA-65 key:

   ```shell
   cast call $SCHEDULE 'promotable(address)(address)' $CANDIDATE --rpc-url $RPC
   cast call $SCHEDULE 'standbyOf(address)(address,bytes32,bytes32,uint64,uint64)' $CANDIDATE --rpc-url $RPC
   ```

   The first command prints the standby key's address. The second prints these, in order:

   1. the standby key's address again;
   2. the `pq_key_id` that the file names;
   3. the release;
   4. the registration's time;
   5. the signer epoch that vouched for the key's registration.

   A strike is the vault's invalidation of a signer epoch's checkpoints, after a proof that the
   epoch's signing key signed two conflicting records. A key stays promotable while it holds a root
   vouch, or a vouch of an epoch that no strike has marked. A strike of every epoch that vouched for
   a key with no root vouch makes it unpromotable. The member then raises `standby_key_excluded`.

   The key's chain of vouches is the list of standby keys that vouched for it, one after another.
   When another member's standby key vouches for yours, that vouching key joins your key's chain.
   Suppose that the vouching key, or any key in its chain, is later promoted. A strike of that key's
   epoch then makes your key unpromotable for good, even with a root vouch. Read your key's chain:

   ```shell
   CHECK=$(cast call $SCHEDULE 'standbyCheck()(address)' --rpc-url $RPC)
   LINEAGE=$(cast call $CHECK 'lineage()(address)' --rpc-url $RPC)
   cast call $LINEAGE 'chainOf(address)(address[])' <standby key> --rpc-url $RPC
   ```

   `<standby key>` is the standby key's address, the `key` field of `standby-registration.json`. The
   last command prints the standby keys in the chain. The first is the key that vouched for yours.
   The command prints `[]` when the operator's signing key vouched for your key.

3. Have the timelock give the key a root vouch, which no strike marks. Use the pattern in
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock)
   with this target and data.

   The key's address is in the trading server's log from its first start, in the `key` field of the
   line `the member's standby key is open`. The trading server logs it before any vouch, so the
   address is known before the timelock approves the release. `standby-registration.json` names the
   same address once a vouch arrives.

   **Changes the live system.** The owner must approve this contract call.

   ```shell
   TARGET=$(cast call $SCHEDULE 'standbyCheck()(address)' --rpc-url $RPC)
   DATA=$(cast calldata 'rootVouch(address)' <standby key>)
   ```

   The call may go in the batch of step 9 of [Stand for election](#stand-for-election). Confirm the
   vouches that the key holds:

   ```shell
   cast call $TARGET 'vouchesOf(address)(bool,uint64[])' <standby key> --rpc-url $RPC
   ```

   The command prints `true` for the root vouch, then the signer epochs that vouched for the key.

   Without a root vouch, a strike of the current epoch can leave no member promotable while every
   member's key rests on that epoch alone. Withdrawals then stay paused until the timelock installs
   the next signer. Each member's trading server raises `standby_keys_single_epoch` while that is
   so.

**Under each new signer epoch, the trading server has the key vouched for again.** It asks the new
epoch's signing key for a vouch, and sends `addVouch` to the schedule's standby check from the
`[liveness]` caller account. The key keeps its earlier vouches, at most four, and keeps its root
vouch whatever follows. Keep the caller account funded. Each such call takes about 1.7M gas, most
of it the vouch's ML-DSA-65 check.

**How to tell it is resolved.** `standby_unregistered` resolves once the key is promotable. A key
that the schedule never took is kept across restarts, and sealing a new key removes the file.

Register the key before the timelock turns rotation on. Start your member's trading server with its
rotation configuration while the switch is still off. The trading server prepares the key, asks the
deployment's operator to vouch for it, and waits for the switch.

**A candidate with no promotable key at an election close is not adopted by its votes, and its votes
do not count towards the quorum.** A member of the latest set keeps its place without a key for
about an epoch, as [Daily turns](#daily-turns) describes. A `setRelease` voids the key, and the
trading server registers a new key for the new release. Move releases early enough in an epoch for
the new key to register before the epoch's close.

**A member whose key is not promotable takes no turn's keys without an admission.** Until the
registration lands, admit the key, as
[Admit your enclave for a take](#admit-your-enclave-for-a-take) describes.

### A promotion

Once `heartbeatMisses` witnessed slots, 3 at launch, pass with no head, a call to `promote()` from
anyone names the next qualified member. The vault moves its signer to that member's standby key, in
a new signer epoch.

- The promotion names the next member in the turn's order that never received the keys of the turn,
  whether or not it was drawn or skipped to. It takes the key holder last.
- A member that held the keys under an assignment of the turn is never named again in that turn.

To read whether a member held the keys, run:

```shell
cast call $SCHEDULE 'heldKeys(uint64,address)(bool)' <turn> <candidate address> --rpc-url $RPC
```

The promoted trading server first fetches what any member holds past its copy. It asks the member
that confirmed the head, then every other member, and then the outgoing operator's archive.

It starts sequencing from its copy at once if the copy holds two things, which the promotion fixed:
the outgoing epoch's latest verified head (`LogHeads.verifiedHeads`), and the vault's latest
checkpoint.

A head is verified once `LogHeads` has checked its ML-DSA signature. `LogHeads.verifyHead` makes the
newest posted head the verified one, as a member's liveness caller does before it promotes.
`promotion_start_refused` pages a copy that cannot start, and the next promotion passes over that
member.

Once the outgoing operator's log carries ML-DSA seals, the promoted trading server first cuts its
copy back. It cuts it to the outgoing signer's last `pq` seal that no command separates from the
command it names.

- **What the cut keeps.** A log head, a member's confirmation and the promotion's own head stand
  only at such a seal. The cut therefore keeps every command that a member confirmed, and every run
  of commands in the log ends on its signer's seal.
- **What the cut drops.** It drops the failed operator's commands after that seal. Under flow,
  that is up to about 5 seconds of them, since the operator puts such a seal in place at least that
  often. When the log is quiet, it is about a second of them.
- **Why.** Those commands were acknowledged to clients. Nothing shows, however, that the operator's
  trading server's ML-DSA key covered them. They therefore cannot stand in a log whose every
  signer's run must end on its own seal.
- **The other members and standbys.** Each one that holds those commands cuts its copy back to the
  same seal, once the promoted server's log does not hold them. It follows on without paging
  `operator_log_rollback`.
- **Copies that still page.** A copy that holds a later seal that the promoted server's log
  contradicts still pages. So does a copy whose files show an earlier seal than the last one that
  its trading server took from the operator.
- **The replaced operator** does not cut the commands that its own key sealed. It sets its log
  aside, as [A replaced operator coming back](#a-replaced-operator-coming-back) describes.
- **Bring a replaced operator back under the release that sealed its keys,** on its own sealing
  directory. A trading server reads only the keys that its own release sealed. Under another
  release, it cuts its tail unrecorded. A member that cannot read the keys that its release sealed
  keeps the tail the same way.
- **A failed cut.** If the promoted trading server's copy, once cut, does not read back to that
  seal, `promotion_start_refused` pages.

The promoted trading server holds the outgoing operator to the identity that its followers checked.

- With that operator's trading server's ML-DSA key checked, the copy must hold that operator's `pq`
  seals, verified under the key. A `signer` entry that names the key is not a seal.
- The copy must also stand as a replay of the whole copy would. Every run of the outgoing operator's
  commands is covered by its seals. The copy ends on its last seal that no command separates from
  the command it names.
- `promotion_start_refused` pages a copy that fails any of these checks.

A promoted trading server's restart checks its copy's tail as any start does. It checks from the
latest in its copy of three points: the checkpoint that the promotion fixed, the vault's latest
checkpoint, or its own seals.

- **What it cuts.** It cuts what its own journal MACs do not cover. The exception is a tail that the
  vault's checkpoint, the posted log head, the head that the promotion fixed, or the copy's end that
  the promotion sealed names. For such a tail, it refuses under Critical `log_tail_unauthenticated`,
  and stops.
- **Before its first command,** the server writes nothing to its copy, so a restart there finds no
  MAC of its own. The promotion seals the end of the copy that it verified with the keys that it
  reseals. That happens in the same write after which a restart resumes the promotion, and the
  restart keeps the copy through that end.
- **A restart never drops** the outgoing operator's commands that the promotion kept.
- **A copy that the host cut short of that end,** even back to the line of a checkpoint that the
  vault holds, refuses the restart under Critical `log_tail_unauthenticated`. That happens before
  the replay or after it. The server then stops, and the next promotion passes over that server's
  member.

Neither that end nor a MAC binds the outgoing operator's `signer` entries or `pq` seals. The
promotion therefore seals the outgoing operator's checked identity with the keys too.

- Every restart holds the copy's entries and seals of that operator to the sealed identity.
- The copy must hold that operator's seals, and each run of its commands must be covered by them,
  even once the server has written after them.
- While the copy ends on that operator's command, the restart requires the copy to end on its seal.
- A copy refuses the restart under Critical `log_tail_unauthenticated`, and the server stops, if it
  fails one of these checks. So does a copy that holds a line that is no entry, or lacks the head or
  checkpoint that the promotion fixed.
- A copy that the server cannot read is tried again.

The promoted trading server records the promotion in `promotion.json` in the sealing directory. A
restart resumes from the copy while the chain records the same promotion, and never cuts the copy
back to the vault's anchor. Its checkpoints and payouts wait for the promotion's finality.

When `promotion_reorged` fires, the latest block no longer records the promotion, and the trading
server has stopped signing.

1. Restart the trading server.

   **Changes the live system.** The owner must approve the restart.

   The trading server waits, signing nothing, until a final block settles the promotion. It resumes
   if the final block records the promotion. Otherwise, it sets the copy, the resealed keys and the
   record aside, renaming each to `*.quarantined-<turn>-<position>-<block time>` beside where it
   was. It then pages `promotion_reorged` again, and follows as a member with a new standby key.

2. Keep the set-aside files for the owner.

### A turn whose member does not take it

A member takes its turn with its first head under its assignment, which `LogHeads` latches. **Post
the first head as soon as the trading server holds the keys.**

`takeWindow` witnessed slots, 2 at launch, after the latest of the boundary's slot, the
assignment's slot and the last signer change's slot, are the window for that latch. To read the
window, run:

```shell
cast call $SCHEDULE 'takeWindow()(uint16,uint16,uint16)' --rpc-url $RPC
```

The command prints the window in slots, followed by its minimum and maximum.

Once the window passes with no latch, a call to `skip()` from anyone names the next listed member in
the turn's order that has held no assignment of the turn. It never names the key holder. The skip
creates a new generation, with no signer change.

- **The key holder** is the candidate whose enclave holds the signer epoch's keys.
- **It is the candidate that owns the release which signed the newest verified head,** as the
  registry's `releaseOwner` reads it, whatever release that candidate has moved to since.
- **That head counts** when it was signed at or after the start of the latest turn drawn while the
  registry named its own operator. Before such a head, the keys are where the epoch found them.

To read the key holder, and that turn, run:

```shell
cast call $LOG_HEADS 'keyHolder()(address)' --rpc-url $RPC
cast call $SCHEDULE 'registryTurn()(uint64)' --rpc-url $RPC
```

The first command prints zero when nothing names a holder. While a turn names the operator, zero
means that the newest verified head's release belongs to no candidate, and every skip and promotion
then reverts with `KeyHolderUnknown`. To read that release and its owner, run:

```shell
EPOCH=$(cast call $VAULT 'signerEpoch()(uint64)' --rpc-url $RPC)
RELEASE=$(cast call $LOG_HEADS 'headRelease(uint64)(bytes32)' $EPOCH --rpc-url $RPC)
cast call $REGISTRY 'releaseOwner(bytes32)(address)' $RELEASE --rpc-url $RPC
```

The last command prints zero for such a release. The refusal ends when a member takes the keys, or
when the timelock approves that release for the candidate whose enclave runs it.

### An unowned release

Use this procedure when `liveness_key_holder_unknown` fires. A member's liveness caller estimated a
skip or promotion that is due, and the schedule refused it with `KeyHolderUnknown`. The alert names
the newest verified head's release. While it lasts, no skip or promotion can pass.

1. Read the release's owner, as the commands above show. The last command prints zero.

2. Clear it in one of two ways. Each changes the live system, so the owner must approve it, with the
   pattern in
   [Calling a contract through the timelock](reference.md#calling-a-contract-through-the-timelock).

   - Bind the release to its candidate: the timelock calls `setReleaseApproval` on the registry for
     the candidate whose enclave runs it, as [Stand for election](#stand-for-election) step 9 shows.
   - Set the vault's current release to one that is bound, with `setCurrentRelease`, as
     [Key recovery](key-recovery.md) shows, so that a member whose release is bound takes the keys.

**How to tell it is resolved.** `liveness_key_holder_unknown` resolves once a skip or promotion is
no longer refused, or none is due.

- An unwitnessed slot, as during a chain outage, restarts the window.
- A promotion's assignment is never skipped.
- No skip is due while the guardian has retired the signer.

Skips act at sequencer confirmation, not at finality. The member named takes the keys, and the key
holder admits it, from the turn's assignment at the custody quorum's latest agreed block. The
holder's log must show the skip's set naming the member with seven days' notice. A skip's member
that upgrades to another approved release hands its keys on only once the log has mirrored the skip
at finality.

Whoever holds the keys hands them on. That is the incumbent, or a member that took them late and was
then skipped, which starts, sequences and hands them to the member now named. A holder whose skip a
reorg removed hands them to the member that the schedule names again.

- A member is found where its heads are newest, then among the turn's other assignments, and then at
  the turn's source and earlier holders.
- A following member moves to the holder when the operator that the registry names fails a stint.
- A skip's member with no copy of the log, or one restarting, reads the skip at its start in the
  same way, before the skip is final.
- A member that handed its drawn turn to a skip's member takes the turn back once a reorg removes
  the skip.
- A holder that the registry no longer names, as one that a later skip or a reorg moved past, does
  not restart as a holder. An incumbent past its boundary does not either. It follows. **Leave its
  sealed keys alone,** because a later skip or the missed-head promotion moves the turn on.

In a set of two or more members, suppose that no assignment of a turn has been latched when
`heartbeatMisses + 1` witnessed slots have passed. The slots count from the later of the boundary's
slot and the last signer change.

- **`promote()` then passes** even while the incumbent posts heads, once the take window of a skip
  that names the current assignment has run. Those heads bind the incumbent's own earlier turn.
- **The promotion names the next qualified member,** and names the incumbent, which holds the keys,
  last. It names the incumbent's own standby key only when no other member qualifies.
- **The incumbent stops by its own clock** before that, because `promotionDueAt()` counts this path
  too.
- **With no member qualifying,** the promotion is refused after the incumbent has stopped. Then use
  the governance fallback, as [When no standby qualifies](standby.md#when-no-standby-qualifies)
  describes. Rotation is turned off, then one batch installs an operator and names its release.

The timelock sets the take window within its deployment bounds, with `setTakeWindow`, while no turn
names the operator. These bounds hold:

- The deployment's minimum window must exceed the switch budget, plus one interval, plus a head's
  inclusion time (`headTolerance`), at the shortest interval that the bounds allow.
- The switch budget covers the daily rotation scenario's measured switch, plus two reads of the
  turn's latest assignment after the stop, one by the holder and one by the successor. Each read is
  ten round trips to the custody providers, one after another, or eleven while a provider's tip is
  past the agreed block. At 100 milliseconds a round trip, the reads add up to 2.2 seconds to the
  measured switch.
- The schedule refuses a take window, through `setTakeWindow`, or a heartbeat rule, through
  `setLiveness`, that would leave the first skip's member no such take before the untaken-turn
  promotion. `(heartbeatMisses - takeWindow) * heartbeatInterval` must exceed the switch budget plus
  the larger of `headTolerance` and the 15 seconds before a promotion at which the member's trading
  server stops signing. To lengthen the window past that, raise `heartbeatMisses` first.

### A replaced operator coming back

Use this section when `superseded_tail_set_aside` fires. The outgoing operator, whether restarted
or still running, follows the promoted member. Its log may hold commands past the last head that its
signer epoch posted, which no member received.

Once a final block shows that the epoch ended, the trading server sets its log aside as
`<log_dir>.superseded-<seq>`. It pages `superseded_tail_set_aside` with the commands that it
dropped, and rebuilds its copy from the promoted member's archive. The dropped commands include
those past its last `pq` seal. The promoted member cut those, and the other members and standbys
drop them without a page.

A member that cannot rule out that it wrote the tail sets its log aside the same way, at the cost of
a rebuild from the archive. Such a member meets both of these conditions:

- It cannot tell that the tail was another member's. That is the case when any of these holds:
  - the copy's latest `TurnTaken` is its own, or another key sealed it;
  - a promotion or skip of the turn to this member was mirrored after it;
  - this member took the turn by a skip (the record `<release>-<generation>.skip.json` beside its
    sealed keys);
  - a later turn began before the tail's end.
- It held the tail's key, or it cannot read the keys that its release sealed. When it cannot read
  them, its log names the file in the warning `reading the keys this node sealed failed`.

A member may have taken a turn by a skip that a reorg removed, or that passed on to a later skip.
Such a member may set aside another member's tail in that turn the same way.

1. Keep the set-aside log for the owner. Clients may have seen answers for the dropped commands.
2. If the warning `reading the keys this node sealed failed` names a sealed key file, restore that
   file from the member's backup, or move it out of the sealing directory if no backup holds it.
   Until then the member sets its log aside at every promotion past another operator whose tail it
   cannot show was another member's.

### Assumptions the rule rests on

- Arbitrum's block timestamps lead true time by no more than 10 seconds, which is the first part of
  the stop margin.
- The enclave's clock runs no more than 500 parts per million slow.
- A sequencer outage produces no blocks, so no slot is marked and no promotion passes. The operator
  stops about `heartbeatMisses` intervals after its last read, and resumes on its first read after
  the outage.
- The delayed inbox and forced inclusion take hours, so nothing in the rule relies on them.
- `headBlocks` must span less than one interval at the block rate that the deployment pins, which is
  200 blocks at 250 milliseconds.

## Parameter votes

Use this section in these cases:

- when the rotation set must change a governed parameter, a listing, a close-spread adoption, the
  access policy or a protocol activation;
- when the rotation set must approve a bug bounty award;
- when `proposal_refused` or `proposal_rejected` fires.

With `[custody.evm.staking.registry.vote]` naming the `ParameterVote` contract over the schedule,
the members of the current rotation set vote on parameter changes while rotation is on. Votes
govern while both of these hold:

- the registry's `rotationEnabled()` is true;
- a current rotation set has members.

To check the second condition, run:

```shell
cast call $SCHEDULE 'currentSetId()(uint32)' --rpc-url $RPC
```

The command prints a nonzero id while a set is current, and `setOf` with that id lists its
candidates. Members can propose only while votes govern.

- **Before votes govern.** The first set takes effect seven days plus the finality margin after the
  close that adopts it. From the start of rotation until then, the operator signs the governed
  commands within its own limits, as with rotation off. It does the same while a current set has no
  members.
- **After the switch turns off,** a drawn turn keeps `rotationEnabled()` true from its boundary,
  until an installation.
- **The trading server mirrors the registry's named turn** with each finalised staking frontier.

While votes govern, the turn's operator keeps signing benchmark rates, its own stress floor, which
is at most level 1 and lapses after 72 hours, and reduce-only. The engine refuses these when the
operator signs them, and they need a vote:

- `SetParams` and `UpsertMarket`;
- the parameter, markup and listing notices;
- close-spread adoptions;
- corporate actions, as [Corporate actions](corporate-actions.md) describes;
- the trading server's own protocol activation and access policy.

A relisting that a runbook asks for, such as a futures contract, a price rule or a calendar, or a
corporate action, is then a normal vote. Propose it at least seven days before it must apply, plus
the window it takes to pass. Propose a corporate action two trading days earlier still.

### Before you propose

- **A command that a release added,** such as a protocol activation or a new field, needs every
  member on a release that knows it. A trading server whose release cannot decode a proposal's bytes
  mirrors the proposal as no command, and the engine refuses it.
- **An access policy** needs every member on a release whose configuration's `[access]` section
  names exactly that policy, with its `source`, and a `max_age` equal to its `max_age_ms`.
- **Once the vote applies,** the log records the policy. A trading server whose configuration names
  no policy, or another, then refuses to start on that log with
  `the configured access policy differs from the public log`. A member on a release whose
  configuration names no policy, or another policy, therefore cannot take its turn. The incumbent
  holds on until that member's release is approved and deployed.

### Propose and vote

1. Write the command as the compact JSON that the engine writes for it. That is the `command` of the
   request that `engine admin` prints, with no spaces, fields in the engine's order, and defaults
   left out. **The engine refuses any other encoding of the same command.**

   A `SetParams` or `UpsertMarket` names every field. Take the current values, with the baseline
   from `GET /v1/house/state`'s `governance` section where a restriction holds one. Change only what
   the vote is for.

2. Propose the command, from a member's candidate account.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $VOTE 'propose(bytes,bool)' 0x<hex of the JSON> <fast> \
     --rpc-url $RPC --account <candidate>
   ```

   `<hex of the JSON>` is the command's JSON in hexadecimal, and `<fast>` is `true` for the fast
   path and `false` for a normal change. The proposal casts the proposer's yes vote.
   `GET /v1/operators` lists the open proposals with their weights, and shows `command: null` for a
   proposal whose bytes are not such an encoding.

3. Each member of the set that the proposal opened under votes, until the window closes.

   **Changes the live system.** The owner must approve this transaction.

   ```shell
   cast send $VOTE 'vote(uint256)' <id> --rpc-url $RPC --account <candidate>
   ```

   `<id>` is the proposal's id. The window is `normalWindow()` or `fastWindow()`. The proposal
   passes when its yes weight is more than two thirds of the set's weight.

**How to tell it is resolved.** A normal change appears in `GET /v1/house/state` under
`governance.pending`, with `applies_at`, and applies at the trading server's first command from
then. A fast-path change appears under `governance.restrictions`, with its `expires_at`.

**When to escalate.** `proposal_refused` means that the engine refused the proposal, for the reason
in the message. `proposal_rejected` means that a passed normal change failed its checks when it came
to apply, for the reason in the message. Propose it again over the current parameters, and tell the
owner.

### A normal change

A normal change needs no notice of its own, because its seven days are the vote's. It takes effect
seven days after the engine logs it. It meets every other bound that the operator's command would
meet:

- a relisting keeps each changed spread band between its launch rate and twice that rate;
- a relisting keeps each changed margin requirement at or above the launch requirement;
- a relisting keeps its market's markout floor;
- new parameters keep every size multiplier at 1x or more;
- new parameters keep each toxicity score tier within 50% of its launch score and add-on;
- the profit fee base stays at or above its launch value, and the fee curve at or above its launch
  curve;
- a close-spread ceiling covers its market's launch close charge.

A market's bull and bear knock-out markets keep ceilings of their own, which no adoption for the
market moves. A vote may adopt a ceiling for a market that has knock-out markets. Adopt the same
ceiling for each of them in the same sitting. Closing a position in a knock-out market is then never
charged more than closing the same position in its market.

A normal change applies only over the baseline that it passed on. A `SetParams` or `UpsertMarket`
whose parameters or market changed in the meantime is refused, rather than undo that change. That
holds whether another vote made the change or, while votes do not govern, the operator made it. A
ceiling adoption is refused likewise while another adoption waits.

**A change that applied while a proposal was still open is
not caught in that way. The proposal carries every field, so check it against the current values
before you vote for it.**

### The fast path

The fast path takes only these changes, with every other field as the baseline sets it:

- a higher margin band or close-out level;
- a stress floor at any level;
- a lower house cap or market cap;
- reduce-only.

A fast-path change applies at once, as a restriction listed under `governance.restrictions` with its
`expires_at`. A fast-path vote on the same command, or on one that holds the same bounds, renews it.
Nothing lifts a restriction early, and new parameters that drop a stress level a restriction holds a
floor at are refused. **A margin raise has no range beyond each band's validation, and closes out at
once the positions it leaves short of margin.**

### Bug bounty awards

Use this when a finding graded under `SECURITY.md` has its fix shipped and its advisory published,
and its award must be proposed, or when the awards' cap must move.

Only a normal vote approves an award or moves the cap. The engine refuses either command when the
operator signs it, and the fast path refuses both. `engine admin` has no command for either, so
write the JSON by hand, exactly as below.

1. Write the award as one line of JSON, with the fields in this order and no spaces:

   ```json
   {"action":"approve_award","recipient":"0x7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e7e","severity":"high","advisory":"GHSA-4v2c-9xq8-jm3w","amount":"50000000000"}
   ```

   - `recipient` is the researcher's address, in lower case.
   - `severity` is `critical`, `high`, `medium` or `low`.
   - `advisory` is the published advisory's identifier, of 1 to 64 letters, digits and hyphens.
     **An advisory is awarded once.** A second award naming an awarded advisory, in any letter case,
     passes the vote and is refused when it would apply, with `proposal_rejected`.
   - `amount` is the scale's amount for the severity in USDC base units, as a decimal string:
     `"250000000000"` for Critical, `"50000000000"` for High, `"10000000000"` for Medium and
     `"1000000000"` for Low. **The engine refuses any other amount when it mirrors the proposal.**

   To move the cap, write instead:

   ```json
   {"action":"set_award_cap","excess_bps":1000,"max":"100000000000"}
   ```

   `excess_bps` is from 500 to 2000, and `max` is from `"50000000000"` to `"250000000000"` USDC base
   units.

2. Propose it with `<fast>` set to `false`, and have the members vote, as
   [Propose and vote](#propose-and-vote) describes.

**How to tell it is resolved.** The proposal appears in `GET /v1/house/state` under
`governance.pending`. Seven days after the engine logs it, `GET /v1/awards` lists the award at the
back of `queue`, or shows the new `cap`. Each epoch close that distributes then pays the queue from
its front, and `GET /v1/awards` shows what each award has been `paid` and is still `owed`.

**When to escalate.** `proposal_refused` names what the engine refused in the award or the cap. Tell
the owner, correct the JSON and propose it again.

## Operator faults

Use this section to prove that a member's enclave signed two histories, or when
`operator_fault_refused` fires. A member whose enclave signs two histories during its turn, as one
whose host rolls it back over the unposted window does, can be proven at fault.

**Never restart your enclave from an older copy of its log during a turn.** A rollback within the
unposted window is the fault that this proves, whatever the host meant by it.

Your configuration names the same `[custody.evm.staking.registry.fault_proof]` contract and penalty
as every member's configuration. In protocol version V70 and later, the log records them. A trading
server whose configuration names none, or others, refuses to start on that log with
`the log records fault proof contract`, so your turn would not start.

1. Take two of the member's `engine.log-head.v2` heads that are of one signer epoch, bind the same
   turn, position and release, and name different links at one seq. The signed stream carries every
   head, and followers relay them. The assignment must have held office under that epoch, which
   `LogHeads` records once a head of the epoch binding it lands while it is the turn's current one:

   ```shell
   cast call $LOG_HEADS 'boundUnder(uint64,uint16,uint64)(bool)' <turn> <position> <epoch> --rpc-url $RPC
   ```

   The command prints `true` when the assignment held office under that epoch.

2. For each head, find the index of the assignment's revision that the head binds. `revisionOf`
   reads the revision stored at one index of a turn's position:

   ```shell
   cast call $SCHEDULE 'revisionOf(uint64,uint16,uint256)' <turn> <position> <index> --rpc-url $RPC
   ```

   The command prints the assignment's candidate and the revision stored at `<index>`.

3. Prove the fault from any funded account.

   **Changes the live system.** The owner must approve this transaction.

   Call `FaultProof.prove(epoch, a, b)` with each head as `LogHeads.postV2` takes it, its signature,
   and the index of the assignment's revision that it binds.

**How to tell it is resolved.** `FaultProven` names the member, once per assignment. The engine then
cuts that member's share of the operator's earnings by a haircut that starts at the recorded penalty
and falls linearly to nothing over its decay. The withheld part goes to stakers.
`GET /v1/house/state`'s `operator_faults` section shows the penalty and when each haircut started,
and the member's history lists each `operator_share_withheld`.

In protocol versions up to V69, a fault that the engine mirrors is credited but cuts nothing. So is
a fault mirrored before the log records the fault proof contract. In both cases,
`operator_fault_refused` fires.

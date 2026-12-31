<!-- prose-check -->
# Reference

This page sets up the tools, shell variables and checks that the other runbooks use. Read it once
before you follow any runbook, and keep open the shell in which you set the variables. The trading
server runs inside an enclave, and commands, configuration keys and output call a running trading
server a node.

This page has these sections:

- [Tools on the administrative workstation](#tools-on-the-administrative-workstation)
- [Variables](#variables)
- [The trading server's attested key and its pin](#the-trading-servers-attested-key-and-its-pin)
- [Health in one minute](#health-in-one-minute)
- [Read the vault and the registry](#read-the-vault-and-the-registry)
- [Calling a contract through the timelock](#calling-a-contract-through-the-timelock)
- [Calling several contracts in one timelock batch](#calling-several-contracts-in-one-timelock-batch)
- [Install a signer's ML-DSA key](#install-a-signers-ml-dsa-key)
- [List the timelock's pending calls](#list-the-timelocks-pending-calls)
- [Repoint the vault's ML-DSA verifier](#repoint-the-vaults-ml-dsa-verifier)
- [Chain finality](#chain-finality)
- [Deadlines that run while the trading server is down](#deadlines-that-run-while-the-trading-server-is-down)
- [Download the public log and verify it](#download-the-public-log-and-verify-it)
- [Where things live on the host](#where-things-live-on-the-host)

## Tools on the administrative workstation

You need these tools on the workstation from which you run the runbooks' commands:

- **`engine`,** the trading server's binary, built from the release tag with the production feature
  so that its configuration checks match the trading server's:

  ```shell
  cargo build --release -p engine-node --features production
  ```

  The binary is written to `target/release/engine`. It provides these commands:
  - `admin`;
  - `replay`;
  - `verify-attestation`;
  - `verify-response`;
  - `verify-frames`;
  - `exit-proof`;
  - `ct-watch`.

  `engine <command> --help` lists each command's flags. To sign as the operator on a Ledger, build
  it with the `ledger` feature as well:

  ```shell
  cargo build --release -p engine-node --features production,ledger
  ```

  On Linux, a build with the `ledger` feature needs libudev.
- **`cast`,** from Foundry, to read the contracts and to send the transactions that you are approved
  to send.
- **`curl`, `jq`, `xxd` and `openssl`.**

**Never put a private key or a passphrase on a command line or in your shell history.** Use a
hardware wallet, or a Foundry keystore with `--account <name>`.

The operator's administrative key is a pair. Its secp256k1 half signs on a Ledger with
`engine admin --ledger`. Its ML-DSA-65 half is a file encrypted under a passphrase, as
[The operator's ML-DSA-65 key](operator-pq-key.md) describes.

A file that only you can read, passed with `--key-file`, can hold the secp256k1 half instead. A key
file is for a development trading server, and for the unattended workers that
[Companion processes](deploy-and-rollback.md#companion-processes) describes.

## Variables

Set these variables in the shell you will run the runbooks from. Each comment names the
configuration key or the call that holds the value.

```shell
export API=https://api.example.com     # the trading server's public API: api.tls.acme.domain
export ENGINE=./engine                  # the binary built above
export CONFIG=node.toml                 # the configuration the running release was started with
export VAULT=0x...                      # custody.vault
export MINTER=0x...                     # custody.evm.minter
export LOG_HEADS=0x...                  # log_heads.contract, if configured
export AVAILABILITY=0x...               # availability.contract, if configured
export INPUT_PROOF=0x...                # checkpoints.input_proof, if configured
export PRICE_VOTE=0x...                 # price_vote.contract, if configured
export BOND_APPEAL=0x...                # the vault's appeal contract, if deployed: watcher.md, "Appeals"
export REGISTRY=0x...                   # custody.evm.staking.registry.contract
export USDC=0x...                       # custody.evm.usdc
export TIMELOCK=0x...                   # the vault's governance(): cast call $VAULT 'governance()(address)'
export PQ_VERIFIER=0x...                # the vault's ML-DSA-65 verifier: cast call $VAULT 'pqVerifier()(address)'
export PQ_KEY_STORE=0x...               # its key store: cast call $PQ_VERIFIER 'keyStore()(address)'
export SCHEDULE=0x...                   # the operator schedule, if rotation contracts are deployed: cast call $REGISTRY 'schedule()(address)'
export SCHEDULE_BLOCK=...               # the block that deployed it, from its deployment's receipt
export RPC=https://...                  # one custody provider, for these reads
export SECRETS=host:port                # the delivery listener, as the host forwards tee.sealing.secrets.listen
export OPERATOR_PQ_KEY_FILE=...         # only with operator.pq_public_key: the key file that pq-keygen wrote
```

Check the chain and the vault:

```shell
cast chain-id --rpc-url $RPC
cast call $VAULT 'usdc()(address)' --rpc-url $RPC
```

The first command prints `42161`, which is Arbitrum One. The second prints the USDC address that
`custody.evm.usdc` names.

## The trading server's attested key and its pin

Every `engine admin` call is pinned to the trading server's TLS key, so the call fails if anything
other than the attested enclave answers. Take the pin from an attestation that you have verified.

1. Download the attestation and verify it:

   ```shell
   curl -sf $API/v1/attestation > attestation.json
   $ENGINE verify-attestation --attestation attestation.json --release release.toml --processor <processor>
   ```

   - `release.toml` is the manifest published with the release that the trading server runs, as
     [Deploy and rollback](deploy-and-rollback.md) describes. A staging guest's is
     `release-staging.toml`, as [Staging](deploy-and-rollback.md#staging) describes.
   - `<processor>` is the product under which AMD's key distribution service issues the host's
     certificates. It is `Milan`, or `Genoa` for a Genoa, Bergamo or Siena host.

   The verifier rejects a quote whose certificate names another product line, or whose CPU model
   the manifest does not list. The command exits with status 0, and prints a line that begins
   `verified:`.

2. Set the pin, the enclave's signing address and its ML-DSA-65 key from the verified attestation:

   ```shell
   export PIN=$(jq -r '.tls_public_key_sha256[2:]' attestation.json)
   export SIGNER=$(jq -r .enclave_address attestation.json)
   jq -r .pq_public_key attestation.json > pq-key
   export PQ_KEY=$(jq -r .pq_public_key attestation.json)
   export PQ_KEY_ID=$(cast keccak 0x$(echo "$PQ_KEY" | base64 -d | xxd -p | tr -d '\n'))
   ```

   - `$PIN` is the SHA-256 hash of the TLS key, which bytes 73 to 105 of the bundle hold. The
     verifier checked that the served `tls_public_key_sha256` is those bytes, so the two agree.
   - `pq-key` holds the enclave's ML-DSA key, whose id the bundle binds, for
     `engine replay --pq-key`.
   - `$PQ_KEY_ID`, the PQ key id, the keccak-256 of the ML-DSA-65 public key, is the
     `ML-DSA key 0x…` that `verify-attestation` printed. The
     bundle binds it, and the verifier checked that the served key hashes to it.

With `[tee.sealing]`, the TLS key survives restarts and upgrades, so the pin changes only when new
keys are made, as [Key recovery](key-recovery.md) describes.

An administrative call has this form:

```shell
$ENGINE admin --config $CONFIG --node $API --pin $PIN <command>
```

`--pin` goes before the command, and so do the flags that choose the operator's keys:

- **The secp256k1 half.** `--ledger` signs it on a Ledger, with the key at `m/44'/60'/0'/0/0` or at
  the path that `--ledger-path` gives. Add `--ledger` to every `engine admin` call in these
  runbooks when the key is on a Ledger. Without it, `engine admin` reads the key from the file that
  `--key-file` or `OPERATOR_KEY_FILE` names, or from `OPERATOR_KEY`.
- **The ML-DSA-65 half.** `--pq-key-file`, or `OPERATOR_PQ_KEY_FILE`, names its key file. When the
  configuration names `operator.pq_public_key`, `engine admin` will not sign without the file.
  It also rejects a file that holds another key, unless `--rotated` follows a rotation, as
  [Rotating to a replacement key](operator-pq-key.md#rotating-to-a-replacement-key) describes.
- **The ML-DSA-65 key file's passphrase.** `engine admin` reads it from the file that
  `--pq-passphrase-file` or `OPERATOR_PQ_PASSPHRASE_FILE` names, or from `OPERATOR_PQ_PASSPHRASE`.
  Otherwise it asks for the passphrase at the terminal, without echo.

The configuration must be the one that the trading server runs, because it names the operator's
keys, and the chain and vault for which the instruction is signed.

## Health in one minute

Use these checks to see the state of the trading server at a glance.

```shell
curl -sf $API/v1/health
curl -sf $API/v1/operator | jq .
curl -sf $API/v1/markets | jq -c '.[] | {id, symbol, open, reduce_only, mark, stress_level}'
curl -s http://<metrics host>:9464/metrics | grep -E '^engine_(withdrawals_paused|market_priced|last_checkpoint_timestamp_seconds|alert_pages_pending|sequencer_queue_depth|tls_certificate_pending) '
```

`<metrics host>` is the address of the trading server's metrics listener. The first command prints
`ok`. The second shows the current operator, any pending rotation, and the last election. The
third shows each market's state. Read the metrics as follows:

- `engine_withdrawals_paused 0` means that withdrawal authorisations are being signed. A value of 1
  means that they are paused, and [Withdrawal stalls](withdrawal-stalls.md) says why.
- `engine_last_checkpoint_timestamp_seconds` is the sequenced time of the instruction that the last
  signed checkpoint covers. It trails the clock while a checkpoint is held back, waiting for the
  previous one to become final.
- `engine_alert_pages_pending` above 0 for long means that pages are not being delivered.
- Every market that has an open session and a feed should read `engine_market_priced` 1. A market
  that reads 0 while `open` is `true` has no price, as
  [A market has no price](feed-and-custody-failures.md#a-market-has-no-price-market_no_price)
  describes.

**The metrics listener is plain HTTP.** It carries no data about individual accounts. Reach it only
from the monitoring network.

## Read the vault and the registry

These calls read the contracts' state at the latest block. `$STORE` is the vault's checkpoint store,
which `checkpointStore()` prints.

- **The vault keeps** `latestSeq`, `latestRoot`, `hasCheckpoint`, `lastCheckpointAt` and
  `claimRoot`. Once the exit has started, it also keeps `exitSeq` and `exitRoot`.
- **The store holds the rest:** `checkpointAt`, `checkpointRoots`, `hasCheckpointAt`,
  `checkpointSignerAt`, `checkpointEpochAt`, the `CheckpointPosted` event, the challenge window and
  the cap on payments against young checkpoints.

```shell
cast call $VAULT 'checkpointStore()(address)'     --rpc-url $RPC   # the contract that holds the checkpoints
cast call $VAULT 'latestSeq()(uint64)'            --rpc-url $RPC   # sequence number of the last posted checkpoint
cast call $VAULT 'latestRoot()(bytes32)'          --rpc-url $RPC
cast call $VAULT 'lastCheckpointAt()(uint64)'     --rpc-url $RPC   # block time of the last checkpoint
cast call $STORE 'checkpointAt(uint64)((bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,address,uint64,uint16,uint64,uint64,uint64,uint64))' <seq> --rpc-url $RPC   # every field stored for a seq (root, prefix, inputs, seal link, points, release, signer, epoch, position, stamp, turn, generation, posted at)
cast call $STORE 'payableFrom(uint64)(uint256)' <seq> --rpc-url $RPC   # when a checkpoint's challenge window ends
cast call $STORE 'uncappedFrom(uint64)(uint256)' <seq> --rpc-url $RPC  # when it stops being young, so uncapped
cast call $STORE 'youngCapRoom()(uint256)'        --rpc-url $RPC   # USDC payments against young checkpoints may still take
cast call $STORE 'latestPastWindow()(bool,uint64,bytes32,uint64)' --rpc-url $RPC   # the checkpoint an exit would take, and its posting
cast call $VAULT 'checkpointSigner()(address)'    --rpc-url $RPC   # the zero address means the guardian retired it
cast call $VAULT 'signerEpoch()(uint64)'          --rpc-url $RPC
cast call $VAULT 'checkpointSignerPq()(bytes32)'  --rpc-url $RPC   # the epoch's PQ key id
cast call $VAULT 'currentRelease()(bytes32)'      --rpc-url $RPC
cast call $VAULT 'releaseGeneration()(uint64)'    --rpc-url $RPC
cast call $VAULT 'withdrawalsPaused()(bool)'      --rpc-url $RPC
cast call $VAULT 'depositsPaused()(bool)'         --rpc-url $RPC
cast call $VAULT 'checkpointsStale()(bool)'       --rpc-url $RPC
cast call $REGISTRY 'rotationEnabled()(bool)'     --rpc-url $RPC
cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC   # candidate, admin key, its ML-DSA-65 key id, release, since
cast call $REGISTRY 'pendingElection()((uint64,address,address,bytes32,bytes32,uint64,bool))' --rpc-url $RPC
```

The trading server acts on the `finalized` block, not the latest one. A change that you have just
sent therefore reaches the trading server only after the delay that
[Chain finality](#chain-finality) describes.

## Calling a contract through the timelock

Every governance call in these runbooks runs through the vault's timelock. These calls include
`setCurrentRelease`, `setSigner`, `setReleaseApproval`, `setRotation` and `setPauses`. The proposer
schedules the call, the delay passes, and the executor runs it. Each runbook gives the call's target
and data, and this procedure gives the steps.

1. Prepare the call:

   ```shell
   TARGET=$VAULT
   DATA=$(cast calldata '<function signature>' <arguments>)
   ZERO=0x0000000000000000000000000000000000000000000000000000000000000000
   SALT=$(cast keccak "<label>")
   DELAY=$(cast call $TIMELOCK 'getMinDelay()(uint256)' --rpc-url $RPC)
   ```

   Set `TARGET` to `$REGISTRY` instead for a call to the registry. `<function signature>` and
   `<arguments>` come from the runbook. `<label>` is any text that no earlier call has used as its
   salt.

2. Have the proposer schedule the call. When the proposer is a multisig, submit this call as a
   multisig transaction.

   **Changes the live system.** The owner must approve the call, and the multisig must sign it.

   ```shell
   cast send $TIMELOCK 'schedule(address,uint256,bytes,bytes32,bytes32,uint256)' $TARGET 0 $DATA $ZERO $SALT $DELAY --rpc-url $RPC --account <proposer>
   ```

3. After the delay, check that the call is ready:

   ```shell
   OP=$(cast call $TIMELOCK 'hashOperation(address,uint256,bytes,bytes32,bytes32)(bytes32)' $TARGET 0 $DATA $ZERO $SALT --rpc-url $RPC)
   cast call $TIMELOCK 'isOperationReady(bytes32)(bool)' $OP --rpc-url $RPC
   ```

   The second command prints `true`.

4. Have the executor run the call:

   **Changes the live system.** The owner must approve the execution, which can be a separate yes
   from the approval to schedule the call.

   ```shell
   cast send $TIMELOCK 'execute(address,uint256,bytes,bytes32,bytes32)' $TARGET 0 $DATA $ZERO $SALT --rpc-url $RPC --account <executor>
   ```

   If the call reverts, `cast` prints the contract's error name. The runbook for the call lists the
   errors to expect.

5. Confirm that the call has run:

   ```shell
   cast call $TIMELOCK 'isOperationDone(bytes32)(bool)' $OP --rpc-url $RPC
   ```

   The command prints `true`. Read the call's effect from the contract, with the read that the
   runbook names. The trading server acts on the call only once the block that holds it is
   `finalized`.

To withdraw a scheduled call before it runs, the proposer cancels it.

**Changes the live system.** The owner must approve the cancellation.

```shell
cast send $TIMELOCK 'cancel(bytes32)' $OP --rpc-url $RPC --account <proposer>
```

## Calling several contracts in one timelock batch

Some runbooks need calls that take effect together, in one transaction and in a fixed order. The
timelock's batch runs the calls in the order listed. If any call reverts, the whole batch reverts
and nothing changes, and the batch stays ready to run again. The steps follow
[Calling a contract through the timelock](#calling-a-contract-through-the-timelock).

1. Prepare the calls, in the order that the runbook gives:

   ```shell
   TARGETS="[<first target>,<second target>]"
   VALUES="[0,0]"
   PAYLOADS="[$(cast calldata '<first signature>' <arguments>),$(cast calldata '<second signature>' <arguments>)]"
   ZERO=0x0000000000000000000000000000000000000000000000000000000000000000
   SALT=$(cast keccak "<label>")
   DELAY=$(cast call $TIMELOCK 'getMinDelay()(uint256)' --rpc-url $RPC)
   ```

   `VALUES` holds one `0` for each call. The runbook gives each call's target, such as `$VAULT` or
   `$REGISTRY`, and its signature and arguments.

2. Have the proposer schedule the batch.

   **Changes the live system.** The owner must approve the batch, and the multisig must sign it.

   ```shell
   cast send $TIMELOCK 'scheduleBatch(address[],uint256[],bytes[],bytes32,bytes32,uint256)' "$TARGETS" "$VALUES" "$PAYLOADS" $ZERO $SALT $DELAY --rpc-url $RPC --account <proposer>
   ```

3. After the delay, check that the batch is ready:

   ```shell
   OP=$(cast call $TIMELOCK 'hashOperationBatch(address[],uint256[],bytes[],bytes32,bytes32)(bytes32)' "$TARGETS" "$VALUES" "$PAYLOADS" $ZERO $SALT --rpc-url $RPC)
   cast call $TIMELOCK 'isOperationReady(bytes32)(bool)' $OP --rpc-url $RPC
   ```

   The second command prints `true`.

4. Have the executor run the batch once the runbook's condition for it holds.

   **Changes the live system.** The owner must approve the execution.

   ```shell
   cast send $TIMELOCK 'executeBatch(address[],uint256[],bytes[],bytes32,bytes32)' "$TARGETS" "$VALUES" "$PAYLOADS" $ZERO $SALT --rpc-url $RPC --account <executor>
   ```

   If a call reverts, `cast` prints its error, and the runbook lists the errors to expect.

5. Confirm that the batch has run, as step 5 of
   [Calling a contract through the timelock](#calling-a-contract-through-the-timelock) does with
   this `OP`. Read each call's effect with the reads that the runbook names.

A batch that reverts, or that a runbook replaces with another, stays ready, and anyone with the
executor role can run it later. Have the proposer cancel a batch that will not run, with its `OP`
from step 3, before scheduling its replacement.

**Changes the live system.** The owner must approve the cancellation.

```shell
cast send $TIMELOCK 'cancel(bytes32)' $OP --rpc-url $RPC --account <proposer>
```

## Install a signer's ML-DSA key

The vault checks each checkpoint and withdrawal against its signer epoch's pair. A signer epoch is
the vault's numbered period under one signing key pair. Each `setSigner` and each promotion starts a
new one. The pair is the enclave's address and its PQ key id, which is the keccak-256 of its
ML-DSA-65 public key.

The vault checks the ECDSA signature first. It then checks the ML-DSA signature through
`$PQ_VERIFIER`, which reads the key's expanded blob from `$PQ_KEY_STORE` by its id.

The blob must be in the store before the `setSigner` that names the key executes. Until it is, every
checkpoint and withdrawal of the new epoch reverts with `InvalidPqSignature`. The store makes the
blob from the key itself, so a blob that it holds is that key's and no other's.

1. Take `$SIGNER`, `$PQ_KEY` and `$PQ_KEY_ID` from the verified attestation, as
   [The trading server's attested key and its pin](#the-trading-servers-attested-key-and-its-pin)
   describes.

2. Deploy the key's blob into the store of every `PqVerifier` that the vault can read once the
   `setSigner` executes. The key is then in place whichever call runs first. The stores are these:

   - `$PQ_KEY_STORE`;
   - the store of the `PqVerifier` that each pending `setPqVerifier` names. Find those calls as
     [List the timelock's pending calls](#list-the-timelocks-pending-calls) describes, and read each
     store with `cast call <its address> 'keyStore()(address)' --rpc-url $RPC`.

   Anyone may send this transaction. Sending it again for a key that the store holds changes
   nothing. It uses about 19.4 million gas, under Arbitrum's 32 million a transaction, and about
   100,000 for a key that the store holds.

   **Changes the live system.** The owner must approve the transaction.

   ```shell
   cast send $PQ_KEY_STORE 'deploy(bytes)' 0x$(echo "$PQ_KEY" | base64 -d | xxd -p | tr -d '\n') --gas-limit 21000000 --rpc-url $RPC --account <account>
   ```

3. Check the blob in each store of step 2, as a reviewer of the timelock proposal does too. Run
   this from a checkout of the release's commit:

   ```shell
   cast call $VAULT 'pqVerifier()(address)' --rpc-url $RPC
   cast call $PQ_VERIFIER 'keyStore()(address)' --rpc-url $RPC
   cast call $PQ_KEY_STORE 'blobs(bytes32)(address,address,bytes32,bytes32)' $PQ_KEY_ID --rpc-url $RPC
   cargo run -p engine-wire --example ml_dsa_65_vectors -- --blob "$PQ_KEY"
   ```

   - The first two commands print `$PQ_VERIFIER` and `$PQ_KEY_STORE`.
   - The third, run for each store of step 2, prints two nonzero addresses and two code hashes.
   - The fourth prints `$PQ_KEY_ID`, and the same two code hashes, rebuilt from the attested key.

   **If a hash differs, or the addresses are zero, do not schedule the `setSigner`.** The store then
   holds no blob for the key, or its expansion differs from the reviewed one.

4. Have the timelock install the pair, as
   [Calling a contract through the timelock](#calling-a-contract-through-the-timelock) describes:

   ```shell
   TARGET=$VAULT
   DATA=$(cast calldata 'setSigner(address,bytes32)' $SIGNER $PQ_KEY_ID)
   ```

   `setSigner` reverts with `NoPqKey` for a zero key id. Before the executor runs it, list the
   pending calls again. Deploy and check the key, as steps 2 and 3 do, in the store of any
   `setPqVerifier` scheduled since. Once the call executes,
   `cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC` prints `$PQ_KEY_ID`.

A promotion by the operator schedule installs the promoted standby key's pair. The pair is the key's
address and the PQ key id that its registration recorded, and the registration stored the key's
blob. `promoteSigner` reverts with `NoPqKey` for a zero key id, as `setSigner` does.

## List the timelock's pending calls

`TimelockController` cannot list the calls that it holds. Read them from its `CallScheduled` events,
from the block that deployed it, `$TIMELOCK_BLOCK`, and keep those still pending:

```shell
cast logs --address $TIMELOCK --from-block $TIMELOCK_BLOCK 'CallScheduled(bytes32 indexed,uint256 indexed,address,uint256,bytes,bytes32,uint256)' --rpc-url $RPC --json |
  jq -r '.[] | .topics[1] + " " + .data' | while read ID DATA; do
    [ "$(cast call $TIMELOCK 'isOperationPending(bytes32)(bool)' $ID --rpc-url $RPC)" = true ] || continue
    cast abi-decode 'f()(address,uint256,bytes,bytes32,uint256)' $DATA | sed -n '1p;3p'
  done
```

Each pending call prints its target, then its calldata.

- A call to `$VAULT` whose calldata starts `0x92e80eb4` is a `setSigner`.
  `cast calldata-decode 'setSigner(address,bytes32)' <calldata>` prints the address and PQ key id
  that it installs.
- A call whose calldata starts `0xc3893d54` is a repoint.
  `cast calldata-decode 'setPqVerifier(address)' <calldata>` prints the `PqVerifier` that it names.

Some providers limit how many blocks one query spans. With such a provider, run the query in parts,
each over a range of blocks that it accepts.

## Repoint the vault's ML-DSA verifier

Use this procedure in either of two cases:

- **A stall.** The vault's `PqVerifier` rejects valid signatures, as a flaw in the verifier, the
  key store or the wrapper would cause. Checkpoints and withdrawals of an epoch that holds an ML-DSA
  key stop until the timelock's call executes.

  The exit's clock runs during a stall. The exit can start `exitPeriod()` after the latest
  checkpoint past its challenge window was posted. Schedule the call as soon as the replacement
  checks out. The timelock's delay is 3 of the exit period's 14 days, as
  [Deadlines that run while the trading server is down](#deadlines-that-run-while-the-trading-server-is-down)
  describes.
- **A forgery.** A report shows the verifier in use accepting a signature that no key made. Nothing
  stops, since the vault still requires the ECDSA signature. The vault's ML-DSA check, however,
  protects nothing until the repoint.

The vault keeps using `$PQ_VERIFIER` until the call executes, and uses the replacement from that
block on. Every key that the vault checks then must therefore already be in the replacement's store.

1. **Pin the fix.** The timelock proposal names the commit of `main` that holds the replacement's
   code, `$FIX_COMMIT`. Check that it is on `main`:

   ```shell
   git fetch origin && git merge-base --is-ancestor $FIX_COMMIT origin/main && echo on-main
   ```

   The command prints `on-main`. **If it does not, stop.** Code that matches a commit outside `main`
   matches only what its author pushed.

2. **List the timelock's pending calls**, as
   [List the timelock's pending calls](#list-the-timelocks-pending-calls) describes, and note each
   pending `setSigner`'s key id.

3. **Deploy the replacement** from any account. Use a clean checkout of `$FIX_COMMIT`, after
   `forge soldeer install` and `forge build` in `contracts/`, as step 2 of
   [Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts) describes.

   - Deploy a new verifier or key store only where the flaw lies.
   - Deploy a new `PqVerifier` over the verifier and the store.
   - Set `NEW_PQ_VERIFIER` to the new `PqVerifier`, and `NEW_PQ_KEY_STORE` to its store.
   - Record each part that you deployed, its address and `$FIX_COMMIT`, in `[pq_stack]` of
     [production-deployment.toml](production-deployment.toml). That section names the commit that
     built each part in use.

   **Changes the live system.** The owner must approve each deployment.

4. **Deploy the keys** into `$NEW_PQ_KEY_STORE`, as step 2 of
   [Install a signer's ML-DSA key](#install-a-signers-ml-dsa-key) describes with
   `$NEW_PQ_KEY_STORE` for `$PQ_KEY_STORE`. Deploy the current epoch's key, and each pending
   `setSigner`'s key from step 2.

   - The epoch's key id is `cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC`. Its
     key is the `pq_public_key` of the attestation of the trading server that holds the vault's
     signing key.
   - A pending `setSigner`'s key is that of the enclave that it installs.
   - Deploying a key that the store already holds changes nothing.

   Deploy too the key of every standby record that a promotion could install. That includes records
   that are not promotable now, and those of delisted candidates.

   - A record whose release approval was withdrawn stays in the schedule. It becomes promotable
     again once the approval is restored.
   - A promotion installs the recorded pair. A binding head is a log head that binds an epoch to a
     turn's assignment. Every checkpoint, withdrawal and binding head of the new epoch therefore
     reverts with `InvalidPqSignature`, unless the replacement's store holds that key.
   - The registry lists only the candidates that it still approves. Take the candidates from the
     schedule's whole `StandbyRegistered` history instead.
   - A candidate's record is `standbyOf(address)(address,bytes32,bytes32,uint64,uint64)`. Its
     first four fields are the key, `pqKeyId`, the release and the registration time. The fifth is
     the signer epoch under which the key was vouched for, directly or through other standby keys.
   - A promotion deletes the record (`StandbyConsumed`). A zero key therefore means that there
     is no record. The candidate registered none, or its record was consumed.
   - The record names the key by its `pqKeyId`. The key is the `pqPublicKey` of the latest
     `StandbyRegistered` event for the candidate with that `pqKeyId`.

   The command below lists each unconsumed record's candidate, `pqKeyId` and key. It checks that
   each key hashes to its `pqKeyId`:

   ```shell
   cast logs --address $SCHEDULE --from-block $SCHEDULE_BLOCK 'StandbyRegistered(address indexed,address indexed,bytes32 indexed,address,bytes32,bytes)' --rpc-url $RPC --json > standby-registered.json
   for TOPIC in $(jq -r '.[].topics[1]' standby-registered.json | sort -u); do
     CANDIDATE=$(cast parse-bytes32-address $TOPIC)
     RECORD=$(cast call $SCHEDULE 'standbyOf(address)(address,bytes32,bytes32,uint64,uint64)' $CANDIDATE --rpc-url $RPC)
     [ "$(sed -n 1p <<< "$RECORD")" = 0x0000000000000000000000000000000000000000 ] && continue
     PQ_ID=$(sed -n 2p <<< "$RECORD")
     for DATA in $(jq -r --arg c $TOPIC '[.[] | select(.topics[1] == $c)] | reverse | .[].data' standby-registered.json); do
       DECODED=$(cast abi-decode 'f()(address,bytes32,bytes)' $DATA)
       [ "$(sed -n 2p <<< "$DECODED")" = $PQ_ID ] || continue
       KEY=$(sed -n 3p <<< "$DECODED")
       [ "$(cast keccak $KEY)" = $PQ_ID ] && echo "$CANDIDATE $PQ_ID $(xxd -r -p <<< ${KEY#0x} | base64 | tr -d '\n')" || echo "$CANDIDATE $PQ_ID MISMATCH"
       break
     done
   done | tee standby-keys.txt
   ```

   Each line names a candidate, its `pqKeyId`, and its public key in base64, the format of
   `$PQ_KEY` in [Install a signer's ML-DSA key](#install-a-signers-ml-dsa-key).

   **If a line prints `MISMATCH`, or a candidate with a record prints no line, stop.** Its
   registration event is not in the range read. Check `$SCHEDULE_BLOCK` and the provider's
   block-range limit, as [List the timelock's pending calls](#list-the-timelocks-pending-calls)
   describes.

   The list may hold keys that need nothing. A key that the store already holds, the epoch's among
   them, changes nothing when deployed again. A record whose key was once the vault's signing key is
   never promotable (`promotable` returns zero for it).

   **Changes the live system.** The owner must approve each transaction.

   Deploy each key on the list into `$NEW_PQ_KEY_STORE`, as step 2 of
   [Install a signer's ML-DSA key](#install-a-signers-ml-dsa-key) does, with `$PQ_KEY` set to the
   line's key:

   ```shell
   cast send $NEW_PQ_KEY_STORE 'deploy(bytes)' 0x$(echo "$PQ_KEY" | base64 -d | xxd -p | tr -d '\n') --gas-limit 21000000 --rpc-url $RPC --account <account>
   ```

   The replacement checks an epoch's checkpoints, withdrawals and heads, and that epoch's key's
   vouches, against the key's blob in `$NEW_PQ_KEY_STORE`.

5. **Check the replacement**, as a reviewer of the timelock proposal does too.

   First, check its code. Hold each part to a build of the commit that built it.

   - Hold a part that step 3 deployed to `$FIX_COMMIT`.
   - Hold a part that step 3 kept to the commit that `[pq_stack]` records for that part. A
     dependency or compiler bump since then changes a build's bytes.
   - For each commit, take a clean checkout of it, and run `forge soldeer install` and
     `forge build` in `contracts/`. Run there the lines for that commit's parts.

   `built` simulates each part's deployment on the chain itself, with the constructor arguments that
   the deployed part holds. The code that it returns therefore carries the same immutables as the
   deployed code:

   ```shell
   deployed() { cast keccak $(cast code $1 --rpc-url $RPC); }
   built() { cast keccak $(cast call --rpc-url $RPC --create "$(forge inspect $1 bytecode)$(cast abi-encode "constructor($2)" "${@:3}" | cut -c3-)"); }
   VERIFIER=$(cast call $NEW_PQ_VERIFIER 'verifier()(address)' --rpc-url $RPC)
   HELPER=$(cast call $VERIFIER 'f1600Helper()(address)' --rpc-url $RPC)
   cast call $NEW_PQ_VERIFIER 'keyStore()(address)' --rpc-url $RPC
   cast call $NEW_PQ_KEY_STORE 'f1600Helper()(address)' --rpc-url $RPC
   deployed $NEW_PQ_VERIFIER; built src/PqVerifier.sol:PqVerifier address,address $VERIFIER $NEW_PQ_KEY_STORE
   deployed $VERIFIER; built src/pq/zknox/ZKNOX_dilithium65.sol:ZKNOX_dilithium65 address $HELPER
   deployed $NEW_PQ_KEY_STORE; built src/pq/PqKeyStore.sol:PqKeyStore address $HELPER
   deployed $HELPER; cast keccak 0x$(tr -d '\n' < src/pq/f1600/f1600_170.hex)
   ```

   The two `cast call`s print `$NEW_PQ_KEY_STORE` and `$HELPER`. Each of the last four lines prints
   the same hash twice. The helper's hash is
   `0x4afb4435879cdf8e50474c7aab2bc3a679caed432550ad6dba64f509309a817b`.

   Then check each key of step 4 against `$NEW_PQ_KEY_STORE`, as step 3 of
   [Install a signer's ML-DSA key](#install-a-signers-ml-dsa-key) checks it.

   Last, run the replacement on the next checkpoint that the trading server signs for the vault.

   - That checkpoint's parent sequence number and root are the vault's `latestSeq()` and
     `latestRoot()`. The checkpoint store's `postCheckpoint` accepts it next. In a stall, it is the
     checkpoint that the trading server is failing to post.
   - The public archive holds completed segments only, so it may not hold that checkpoint yet. Read
     it from the trading server's stream, which reads the log from storage, including the segment
     that it is still writing.
   - Connect a WebSocket client to `$API/v1/stream?from=<latestSeq()>`. Take the checkpoint message
     with that parent, whose fields
     [the API reference's stream section](../../docs/api.md#the-stream) gives.
   - Write its signed fields as the store's `Checkpoint` tuple in `$CHECKPOINT`:
     `(seq,root,true,parent seq,parent root,prefix,stamp,inputs,epoch,turn,position,release,generation,seal_link,points)`.
     Take them from the message's `seq`, `root`, `parent` and `v3` object. Use `false` and zeros for
     a checkpoint with no parent.
   - Its ML-DSA signature, the message's `pq_signature` in base64, is `$PQ_BASE64`.

   The store builds the `engine.checkpoint.v3` digest that the enclave signed:

   ```shell
   PQ_SIGNATURE=0x$(base64 -d <<< "$PQ_BASE64" | xxd -p | tr -d '\n')
   STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
   DIGEST=$(cast call $STORE 'checkpointDigest((uint64,bytes32,bool,uint64,bytes32,bytes32,uint64,bytes32,uint64,uint64,uint16,bytes32,uint64,bytes32,bytes32))(bytes32)' "$CHECKPOINT" --rpc-url $RPC)
   KEY_ID=$(cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC)
   BAD=${PQ_SIGNATURE:0:200}$(printf '%02x' $(( 0x${PQ_SIGNATURE:200:2} ^ 1 )))${PQ_SIGNATURE:202}
   cast call $PQ_VERIFIER 'verify(bytes32,bytes32,bytes)(bytes4)' $KEY_ID $DIGEST $PQ_SIGNATURE --rpc-url $RPC
   cast call $NEW_PQ_VERIFIER 'verify(bytes32,bytes32,bytes)(bytes4)' $KEY_ID $DIGEST $PQ_SIGNATURE --rpc-url $RPC
   cast call $NEW_PQ_VERIFIER 'verify(bytes32,bytes32,bytes)(bytes4)' $KEY_ID $DIGEST $BAD --rpc-url $RPC
   ```

   The replacement accepts the checkpoint with `PqVerifier`'s magic value, `0xde12c640`. It rejects
   the checkpoint with one bit flipped, `0xffffffff`.

   - **In a stall,** the verifier in use rejects the checkpoint, `0xffffffff`. If it accepts the
     checkpoint, the stall lies elsewhere. Go back to
     [Posting fails](withdrawal-stalls.md#posting-fails).
   - **In a forgery,** the verifier in use accepts the checkpoint, and the replacement must also
     reject the report's forgery. Set the forgery's key id, digest and signature as
     `$FORGED_KEY_ID`, `$FORGED_DIGEST` and `$FORGED_SIGNATURE`. Deploy its key into
     `$NEW_PQ_KEY_STORE` too, as step 4 deploys a key. Then run:

   ```shell
   cast call $PQ_VERIFIER 'verify(bytes32,bytes32,bytes)(bytes4)' $FORGED_KEY_ID $FORGED_DIGEST $FORGED_SIGNATURE --rpc-url $RPC
   cast call $NEW_PQ_VERIFIER 'verify(bytes32,bytes32,bytes)(bytes4)' $FORGED_KEY_ID $FORGED_DIGEST $FORGED_SIGNATURE --rpc-url $RPC
   ```

   The verifier in use accepts the forgery, `0xde12c640`, which is the reason for the repoint. The
   replacement rejects it, `0xffffffff`.

   **If any check above fails, do not schedule the call.** The code checks rule out a replacement
   built from other code, such as a verifier that accepts every signature. The flipped and forged
   signatures catch a replacement that accepts what no key made.

6. **Check the current epoch again, then schedule the repoint.** A `setSigner` scheduled after step
   2 may have executed since. Its installer, finding no pending repoint, deployed its key into
   `$PQ_KEY_STORE` alone. Read the epoch's key id again, and check that `$NEW_PQ_KEY_STORE` holds
   its blob:

   ```shell
   KEY_ID=$(cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC)
   cast call $NEW_PQ_KEY_STORE 'blobs(bytes32)(address,address,bytes32,bytes32)' $KEY_ID --rpc-url $RPC
   ```

   The second command prints two nonzero addresses. It may print zero addresses, or `$KEY_ID` may
   not be the id that step 4 deployed. If so, deploy and check that key in `$NEW_PQ_KEY_STORE`, as
   step 4 and step 5's key check do. In that case, also run step 5's last check again on the next
   checkpoint, under `$KEY_ID`.

   Then schedule the repoint, as
   [Calling a contract through the timelock](#calling-a-contract-through-the-timelock) describes:

   ```shell
   TARGET=$VAULT
   DATA=$(cast calldata 'setPqVerifier(address)' $NEW_PQ_VERIFIER)
   ```

   **Changes the live system.** The owner must approve this contract call, and the multisig signs
   it. `setPqVerifier` reverts with `ZeroAddress` for an address with no code.

7. **Before the executor runs it,** list the pending calls again, as step 2 does.
   - Deploy and check in `$NEW_PQ_KEY_STORE` the key of any `setSigner` scheduled since, as step 4
     and step 5's key check do.
   - Deploy too the `pqPublicKey` of every `StandbyRegistered` event that the schedule emitted since
     step 4 read it, as step 4 does, whatever candidate it names. A registration stores its blob in
     the store of the verifier in use when it lands.
   - Read the epoch's key id again, and check its blob in `$NEW_PQ_KEY_STORE`, as step 6 does, for a
     `setSigner` that executed since.

   **Changes the live system.** The owner must approve each key deployment, and, as a separate yes,
   the execution of the repoint, which the executor sends.

   Then execute. Once it has executed, `cast call $VAULT 'pqVerifier()(address)' --rpc-url $RPC`
   prints `$NEW_PQ_VERIFIER`, the next post succeeds, and `latestSeq()` rises. Set `PQ_VERIFIER` and
   `PQ_KEY_STORE` to the replacement's.

8. **Once it has executed,** deploy into `$NEW_PQ_KEY_STORE` the `pqPublicKey` of every
   `StandbyRegistered` event that the schedule emitted between two blocks, as step 4 does. The range
   runs from the block of step 7's deployments through the block that executed the repoint.

   A registration that landed in between stored its blob in the old store. Deploying a key that the
   new store already holds changes nothing. Until its blob is there, a promotion of that key's
   member gives an epoch whose checkpoints, withdrawals and binding heads fail.

   **Changes the live system.** The owner must approve each key deployment.

## Chain finality

Production custody runs on Arbitrum One, whose chain id is 42161. The trading server uses two block
tags, which `crates/node/src/config/custody.rs` defines:

- **`latest`, less `confirmations` blocks,** decides when a deposit is credited to a trading
  account.
- **`finalized`** decides when a deposit's principal can be withdrawn. Every checkpoint must also be
  `finalized` before the next one is relayed.

On Arbitrum One, a block becomes `finalized` once its batch has been posted to Ethereum and about
one Ethereum finality period, around 15 minutes, has passed. The wait is therefore the time until
the block's batch is posted, plus about 15 minutes.

A withdrawal is authorised only once a checkpoint that covers it is `finalized`. A simulation found
that wait to be 13 to 27 minutes, assuming Ethereum's 13-minute finality, `checkpoint_every = 1000`,
and 30 to 100 instructions a second. The wait has not been measured on Arbitrum One, and the time
until a block's batch is posted comes on top. Measure the wait on the launch deployment, and replace
any figure here that the measurement contradicts.

A governance change such as `setSigner` or `setCurrentRelease` also reaches the trading server only
once its block is `finalized`.

## Deadlines that run while the trading server is down

These deadlines count from the vault's last accepted checkpoint, `lastCheckpointAt()`. The exception
is `exitPeriod`.

`exitPeriod` counts from the posting of the latest checkpoint whose challenge window has passed,
whether or not a challenge holds it. The checkpoint store's `exitDueAt(exitPeriod)` gives when it
ends. A checkpoint therefore holds the exit off only once its window has passed.

The table gives each deadline's launch value. The contract's own value is the one that applies, so
read it.

| After | What happens | Read it with |
| --- | --- | --- |
| `staleAfter`, 1 day at launch | The vault rejects every deposit, including house capital, until a checkpoint is posted. | `cast call $VAULT 'staleAfter()(uint64)' --rpc-url $RPC` |
| The liveness timeout, 3 days | While rotation is on, anyone may promote the top standby, as [Running as a standby](standby.md) describes. | `cast call $REGISTRY 'parameters()(uint64,uint64,uint16,uint16,uint16,uint256,uint64)' --rpc-url $RPC`, whose last value is the timeout |
| The timelock's delay, 3 days | Any governance fix, including `setSigner`, takes at least this long to run. | `cast call $TIMELOCK 'getMinDelay()(uint256)' --rpc-url $RPC` |
| `exitPeriod`, 14 days | Anyone may start the permanent exit against the latest settled checkpoint, which the vault then keeps as `exitSeq` and `exitRoot`. Signed withdrawals, checkpoints and distribution claims then stop for good. | `cast call $VAULT 'exitPeriod()(uint64)' --rpc-url $RPC` |

**A recovery that needs the timelock must start early enough for the delay to run out before
`exitPeriod`.** [Checkpoints cannot resume](incident-response.md#checkpoints-cannot-resume) says
when to decide.

## Download the public log and verify it

The log is public. Its completed segments and their manifest are served under `/v1/archive/`, and
anyone can replay them.

1. Download the manifest and every segment that the trading server holds. With
   `archive.local_window`, the server answers `308` for a segment that its host no longer holds,
   which the archive's bucket holds in ranges. The loop keeps no file for such a segment:

   ```shell
   mkdir -p archive
   curl -f --retry 5 -o archive/manifest.jsonl $API/v1/archive/manifest.jsonl
   jq -r '.file' archive/manifest.jsonl | while read -r f; do
     code=$(curl -s --retry 5 -o "archive/$f" -w '%{http_code}' "$API/v1/archive/$f")
     [ "$code" = 200 ] || rm -f "archive/$f"
   done
   ```

2. Replay the log. The command first puts back the segments that the server redirected, from the
   bucket that the trading server's configuration names:

   ```shell
   $ENGINE replay --log archive --archive-config <node config>
   ```

   `archive` then holds the whole log, which the procedures that use this download read.

   Without the configuration, `$ENGINE replay --log $API` downloads the whole log through the server
   and its bucket into a temporary directory, and replays it. It keeps no copy. It therefore
   verifies the log, but leaves `archive` without the redirected segments, which those procedures
   need.

   The command prints these lines:

   - a line that begins `verified:`, and names the number of instructions and checkpoints, the final
     root, the protocol versions and the operator;
   - a line that names the checkpoint signing keys;
   - a line that says how far the signing keys' ML-DSA seals cover the log:
     `PQ-covered through seq N; M commands after it`. It says instead that the cover is unchecked
     when no identity was given, or the log was replayed in ranges from snapshots.

   Lines about snapshot ranges, skipped snapshots, withdrawals awaiting release and a carried
   genesis may follow. A command that exits with an error is a failure.

`replay` verifies every checkpoint's root and signature.

- **To pin the signing key as well,** add `--signer $SIGNER --pq-key pq-key`, with the key file that
  step 2 of
  [The trading server's attested key and its pin](#the-trading-servers-attested-key-and-its-pin)
  writes. `--signer` alone is rejected.
- **For a log whose signing key has changed,** give one `--attestation` and `--release` pair for
  each signing key, in order.
- **To check against the vault's signer epochs too,** add the trading server's configuration.
  The replay then checks the signing-key history, and each checkpoint's and authorisation's ML-DSA
  half.

The configuration's `[checkpoints] rpc_url` names its key by a delivered secret,
`{checkpoint_rpc_key}`, which nothing delivers outside the enclave. That endpoint also signs the
relayer's transactions.

Give the replay a copy of the configuration whose `rpc_url` is a read-only endpoint of the vault's
chain. It may come from any provider, with its key written into the URL, such as
`rpc_url = "https://<provider>/v2/<key>"`. The replay only reads the vault at a finalized block:

```shell
$ENGINE replay --log archive --custody-config <copy of the node config> --signer $SIGNER --pq-key pq-key
```

After the PQ cover, it prints a line that counts three kinds of ML-DSA half:

- those that verify under the vault's keys;
- those under an epoch's key that neither `--pq-key` nor the log's `signer` entries give;
- those in an epoch for which the vault records no ML-DSA key.

It then prints the newest checkpoint's verdict:
`newest checkpoint: seq <seq>, signer epoch <epoch>: both halves verify under ML-DSA key id <id>`. A
half that is missing, or does not verify under its epoch's key, fails the replay, naming its
sequence number.

The archive holds completed segments only. The segment still being written, which holds the newest
instructions, is not in it.

## Where things live on the host

The image mounts a data disk at `/data` and a log disk at `/data/log`, and nothing else persists.

| Path | What it holds | Keep a copy? |
| --- | --- | --- |
| `/data/config.toml` | The configuration. Its SHA-256 hash is bound into the attestation. | Yes. It is also the release's configuration. |
| `/data/log` | The event log and `manifest.jsonl`, with `checkpoint-submission.json`, `log-head-submission.json` and their `.lock` files beside the segments. | Yes, continuously, as described below. |
| `/data/history` | The account history index and the marks cache, both rebuilt from the log. | No. |
| `/data/snapshots` | With `[snapshots]`, the recovery caches, the authenticated account history index and the segment catalog. | No. |
| `/data/daily-snapshots` | With `[daily_snapshots]`, the engine's state at the first checkpoint of each UTC day, and its manifest. | Optional. [Daily snapshots](restart-and-recovery.md#daily-snapshots) describes them. |
| `/data/alerts` | The alert outbox, which holds pages not yet delivered. | Yes, together with the log. |
| `/data/keys` | The sealed enclave keys, one file for each release and generation, and the delivered secrets, one `<release id>.secrets.json` for each release. | A copy is useless on another chip. Keep one anyway, as proof of what was sealed. |
| `/data/custody-cursor.json`, `/data/staking-cursor.json` | The points from which the deposit and staking scans resume. | Optional. Without a cursor, the scan starts at `custody.evm.start_block`. |
| `/data/new-key`, `/data/predecessor` | One-off markers, which the image removes before it starts the engine. | Never. |

Copy the log off the host by downloading the archive, as
[Download the public log and verify it](#download-the-public-log-and-verify-it) describes, to two
stores that do not share a failure. Keep the active segment from a standby's copy, as
[Running as a standby](standby.md) describes. A standby and a successor operator read from the
archive mirrors when the trading server is down.

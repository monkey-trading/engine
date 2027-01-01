<!-- prose-check -->
# Move to a new vault

Use this runbook once, at public launch, to move the protocol from the alpha's vault to the launch
vault. The alpha is the deployment that runs before public launch, on a vault that holds mock USDC.
The launch vault holds real USDC. The move keeps MONKEY, its stakes and every bug bounty award, and
starts a new log on the launch vault. Its genesis carries MONKEY's entitlements and the awards, and
the new log mirrors the stakes again from the staking contract.

The steps use the shell variables that [Variables](reference.md#variables) sets up, and the ones
that [Variables for the move](#variables-for-the-move) adds. Commands, configuration keys and output
call a running trading server a node. Every step marked **Changes the live system** needs its own
approval, and an approval for one step does not cover the next.

- [Know before you start](#know-before-you-start)
- [Variables for the move](#variables-for-the-move)
- [Timeline](#timeline)
- [Before the alpha deploys](#before-the-alpha-deploys)
- [Prepare the launch](#prepare-the-launch)
- [Stop the alpha](#stop-the-alpha)
- [Start the launch log](#start-the-launch-log)
- [Open to the public](#open-to-the-public)
- [The carried genesis holds or is refused](#the-carried-genesis-holds-or-is-refused)
- [Restore the alpha](#restore-the-alpha)
- [After the move](#after-the-move)

## Know before you start

- **What the launch log carries.** Its genesis carries, from the alpha's final accepted checkpoint,
  each account's MONKEY entitlement in full, every bug bounty award, and the emission schedule with
  its totals. The engine proves every carried value against the alpha's checkpoint root. It checks
  that no entitlement or award is left out.
- **The genesis carries no stake.** It records the point to which the alpha had mirrored the
  staking contract, and the alpha's total staked. The launch trading server then mirrors the
  staking contract's events again, from its deployment to that point.
- **No distribution epoch closes** until the stakes that the launch log mirrors again reach the
  alpha's total at that point. That leaves each account with the stake that it held in the alpha.
- **What stays behind.** USDC balances, positions, working orders, withdrawal approvals, deposits,
  session keys, volume tiers, toxicity scores, elections, rotation sets, turns, pending votes and
  the awards' cap do not carry. The alpha's USDC stays on the alpha vault, and only the alpha
  vault's exit pays it, in mock USDC.
- **Staking distributions start at zero.** The launch vault pays no distribution that the alpha
  allocated, because the alpha paid its distributions in mock USDC.
- **Awards are carried unpaid.** An award that the alpha paid in mock USDC counts as unpaid. The
  launch log pays each carried award in full from its distributions, oldest first, under the launch
  cap on award payments.
- **MONKEY claims continue.** `MonkeyMinter` keeps one count of what each account has claimed across
  both vaults. An account that claimed part of its entitlement from the alpha claims the rest from
  the launch vault's checkpoints, and nothing is minted twice.
- **The minter's limit.** The minter limits the total that it mints to the emissions released by the
  block's time. That limit counts what both vaults' claims minted. Claims pause from the retirement
  of the alpha's signer in step 8 until the launch log's first checkpoint in step 11. The launch
  trading server signs that checkpoint once it has mirrored the stakes again.
- **Emission periods before the launch log allocate nothing.** The period that the alpha was in at
  its final checkpoint, and every period until the launch log's first instruction after its genesis,
  allocate no MONKEY. Their budgets are cancelled. The halving schedule continues from the alpha's
  start.
- **Rotation pauses across the move.** No standby can be promoted from the alpha's last drawn
  turn until a rotation set adopted after the move has waited out its seven-day notice in the launch
  log. Only the timelock's install fallback can replace a failed operator in that time.
- **The public opening is at least eight days after the launch log starts.** Every launch trading
  server runs frozen until then, so that no client request is admitted. A deposit sent straight to
  the launch vault before the opening is credited. Its account can trade or withdraw from the
  opening on.
- **The alpha's log stays published for good.** The launch log's audit starts from the alpha's final
  checkpoint, so anyone who verifies the launch log needs the alpha's whole log.
- **Contracts.** `MonkeyToken`, `MonkeyMinter`, `Staking`, `OperatorRegistry`, the timelock,
  `SeedReceiver`, `SeedRelay` and `RegistryLens` are kept. The launch vault is deployed, with its
  exit verifier, checkpoint store and deposit counter. New `LogHeads`, `OperatorSchedule`,
  `ParameterVote`, `FaultProof`, `InputProof` and `BondEscrow` contracts are deployed for it. The
  alpha's contracts stay on chain. The console must show only the launch contracts.
- **Dispute contracts.** `Staking` accepts reservations and slashes only from the dispute contracts
  of the vault that the registry follows (`isDisputeContract`). The alpha's vault names none. When
  batch B moves the registry to the launch vault, the alpha's vault stops being asked, and the
  launch vault's dispute contracts can slash. The launch vault must answer
  `isDisputeContract(address)` for each of them.
- **The timelock's delay is three days.** From the first scheduling to the launch log's first
  instruction takes about six days.

## Variables for the move

Set these beside the variables in [Reference](reference.md#variables). `$VAULT`, `$LOG_HEADS` and
`$API` name the launch deployment from step 3 on, and so does `$USDC`, real USDC, which the launch
vault holds.

```shell
export ALPHA_VAULT=0x...       # the alpha's vault: [genesis.carry] vault in the launch configuration
export ALPHA_SCHEDULE=0x...    # cast call $REGISTRY 'schedule()(address)' before step 10
export ALPHA_API=https://...   # the alpha's public API
export MINTER=0x...            # custody.evm.minter, kept across the move
export STAKING=0x...           # custody.evm.staking.contract, kept across the move
export SCHEDULE=0x...          # the launch schedule: custody.evm.staking.registry.schedule
export RECORD=0x...            # its governance record: cast call $SCHEDULE 'governanceRecord()(address)'
export VOTE=0x...              # the launch ParameterVote: custody.evm.staking.registry.vote.contract
export FAULT_PROOF=0x...       # the launch FaultProof: custody.evm.staking.registry.fault_proof.contract
export INPUT_PROOF=0x...       # the launch InputProof: checkpoints.input_proof
export BOND_ESCROW=0x...       # the launch BondEscrow, which holds challenge bonds for the launch vault's disputes
export HOLDS=0x...             # the launch CheckpointHolds: cast call $STORE 'holds()(address)'
export AVAILABILITY=0x...      # the launch Availability: availability.contract
export PRICE_VOTE=0x...        # the launch PriceVote: price_vote.contract, and [vote] contract for engine vote
export BOND_APPEAL=0x...       # the launch BondAppeal, which hears appeals of held self-bond shares
export CANDIDATE=0x...         # the launch operator's candidate account
export ADMIN_KEY=0x...         # the launch operator's admin key: operator.public_key's address
export ADMIN_PQ_KEY_ID=0x...   # its ML-DSA-65 key's id: operator.pq_public_key's, jq -r .key_id <its key file>
export DIGEST=0x...            # the launch release's launch measurement
export CONFIG_HASH=0x...       # the launch release's configuration hash
export PROGRAM=0x...           # the launch release's guest program hash, its manifest's [guest] program
```

## Timeline

T0 is the day the alpha stops taking deposits.

| When | Step |
| --- | --- |
| Before the alpha deploys | 1. Check that MONKEY's minter is `MonkeyMinter` |
| At least ten days before T0 | 2. Move the alpha to a release that runs V90 |
| By T0 − 3 days | 3. Deploy the launch contracts, 4. prepare the launch release, 5. schedule batches A, B and C |
| T0 | 6. Run A and C, boot the launch trading server, and schedule D |
| T0 to about T0 + 2 days | 7. Freeze the alpha, 8. retire its signer, 9. build the carry |
| Once the alpha's drawn turns end | 10. Run B |
| About T0 + 3 days | 11. Run D, 12. verify, 13. deposit house capital |
| After step 13 | 14. Turn rotation back on |
| At least eight days after step 11 | 15. Open to the public |

## Before the alpha deploys

### 1. Check that MONKEY's minter is `MonkeyMinter`

The move keeps MONKEY only if `MonkeyMinter` has been MONKEY's minter from the alpha's deployment
on. A token that another contract mints can never move to the launch vault.

```shell
export MONKEY=$(cast call $MINTER 'monkey()(address)' --rpc-url $RPC)
cast call $MONKEY 'minter()(address)' --rpc-url $RPC
cast call $STAKING 'monkey()(address)' --rpc-url $RPC
cast call $MINTER 'vault()(address)' --rpc-url $RPC
cast call $MINTER 'periodBudget()(uint256)' --rpc-url $RPC
cast call $MINTER 'emissionsStart()(uint256)' --rpc-url $RPC
cast call $MONKEY 'burn(uint256)' 0 --from $MINTER --rpc-url $RPC
```

The first command prints `$MINTER`, the second prints `$MONKEY`, and the third prints
`$ALPHA_VAULT`. The fourth prints the `[minter]` value `period_budget` of
[production-deployment.toml](production-deployment.toml), and the fifth its `start` in seconds since
the Unix epoch. The minter keeps both for good, and the launch log carries the alpha's emission
schedule, so both must be the alpha's `init-emissions` values.

The sixth command simulates a burn of nothing from the minter's address and prints `0x`. It reverts
for a MONKEY that has no `burn` function. Each dispute contract calls that function to burn its share
of a slashed self-bond, at once or once no appeal of the share is upheld. The simulation needs a
sender other than the zero address, since the token rejects a burn from the zero address.

**Approval:** the owner, as part of the alpha's deployment.

**If it fails:** if MONKEY's minter is any other address, do not deploy the alpha. The move could
not keep MONKEY.

Deploy the contracts again before the alpha starts in either of these cases:

- the minter's budget or start is not the file's;
- the simulated burn reverts.

Deploy them from the release's commit, with the file's values. Start from step 2 of
[Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts). Use a deployer key that has
sent nothing, so that each address is planned again.

- A new minter means a new token, and therefore a new registry and staking contract.
- The vault accepts its registry only once. A new registry therefore means a new vault, and every
  contract that names the vault, the registry or the schedule, as
  [Replace staging's contracts](deploy-and-rollback.md#staging) lists them.

## Prepare the launch

### 2. Move the alpha to a release that runs V90

The launch log can check the stakes that it mirrors again only if the alpha's root holds its total
staked. The root holds it in protocol version V90 and later.

Every alpha member moves to a release whose build's `ProtocolVersion::LATEST` is V90 or later, as
[Before a new protocol version](operator-candidate.md#before-a-new-protocol-version) and
[Upgrade while you are the operator](operator-candidate.md#upgrade-while-you-are-the-operator)
describe.

While votes govern, the activation waits for a passed vote and its seven-day notice. Propose it at
least ten days before T0, as [Parameter votes](operator-candidate.md#parameter-votes) describes.

```shell
curl -sf $ALPHA_API/v1/benchmarks | jq -r .protocol_version
```

The command prints `v90`, or a later version.

The alpha deploys and runs a release at or after the one that names the registry's admin key pairs
(`V111`), with the hybrid vault, registry and schedule. The registry is kept for the launch, so the
alpha's registry is the launch's.

**Changes the live system.** The owner approves each release, and the multisig signs the timelock's
approvals.

**If it fails:** follow [Roll back](deploy-and-rollback.md#roll-back). Once the alpha's log has
activated V90, no build older than V90 can read it.

### 3. Deploy the launch contracts

First deploy the launch vault's ML-DSA-65 verifier from another account, as step 2 of
[Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts) describes. From the same
account, deploy the exit verifier's blueprint, as step 3 there describes. Then, from one deployer
account, deploy these in this order:

1. `Vault` on real USDC, with the checkpoint store's terms and its dispute contracts as its last
   two arguments. The vault creates its exit verifier from the blueprint, its checkpoint store and
   its deposit counter;
2. `CheckpointHolds` over the launch vault;
3. `LogHeads` for the launch vault;
4. `OperatorSchedule` over the kept registry, the kept `SeedReceiver` and the new `LogHeads`;
5. `ParameterVote` over the new schedule;
6. `FaultProof` for the launch vault, with the share of a slashed self-bond to hold for an appeal;
7. `InputProof` for the launch vault, with the allowed lag and the share;
8. `BondEscrow` for the launch vault on real USDC;
9. `Availability` over the launch vault and the escrow, with the share;
10. `PriceVote` over the launch vault and the escrow, with the share;
11. `BondAppeal` over the launch vault and the price vote;
12. `ReplayDisputeTakeOver` over the launch vault, the escrow and `Availability`;
13. `ReplayDisputeExtension` over the same contracts and the take-over extension;
14. `ReplayDispute` over the same contracts and the extension.

Plan the addresses with `cast compute-address`. Use the constructor values that these sections give:

- [Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts);
- [Deploy the rotation contracts](deploy-and-rollback.md#deploy-the-rotation-contracts);
- [Deploy the bond escrow](deploy-and-rollback.md#deploy-the-bond-escrow);
- [Deploy the holds and availability challenges](deploy-and-rollback.md#deploy-the-holds-and-availability-challenges);
- [Deploy the price vote](deploy-and-rollback.md#deploy-the-price-vote);
- [Deploy the appeal contract](deploy-and-rollback.md#deploy-the-appeal-contract);
- [Deploy the replay dispute game](deploy-and-rollback.md#deploy-the-replay-dispute-game).

The replay dispute game and its two extensions come last, so the addresses planned before them
hold. Nothing names any of the three contracts when it deploys, so none of them needs a planned
address.

The launch vault does not name the game among its dispute contracts. The game therefore takes no
bond, holds no checkpoint and strikes nothing until the timelock names it. The same timelock batch
names the step verifier and the record of each release's guest program, once both are deployed.
That batch comes after the move, as
[Name the replay dispute game](deploy-and-rollback.md#name-the-replay-dispute-game) describes.

The launch vault's signer pair is a placeholder until step 11. It must be the keyless `$PLACEHOLDER`
and `$PLACEHOLDER_PQ` that [Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts)
derives, for two reasons:

- From batch B until D runs in step 11, `MonkeyMinter` mints against the checkpoints that the launch
  vault's signer posts.
- Until D, a key for that signer could also pay itself any USDC deposited to the launch vault.

Do not set the launch vault's registry here, because batch B sets it after the registry has moved.

The launch vault takes the checkpoint store's terms as its second-to-last constructor argument.
They are the tuple `(900,3600,1000,86400,$HOLDS,1048576)` from `[vault]` in
[production-deployment.toml](production-deployment.toml):

- the timestamp tolerance of 900 seconds;
- the challenge window of 3,600 seconds;
- the cap of 1,000 basis points of the vault's USDC on payments against young checkpoints;
- the 86,400 seconds that a checkpoint stays young;
- the planned address of the vault's holds;
- the most instructions that a checkpoint may cover after its parent, 1,048,576.

The last argument is the list of dispute contracts that the vault names. It holds the launch
`FaultProof`, `InputProof`, `Availability`, `PriceVote` and `BondAppeal`, written
`"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY,$PRICE_VOTE,$BOND_APPEAL]"`. Their addresses and the
holds' address are planned with the others, so they are known before the vault deploys.

The vault creates its exit verifier at its CREATE nonce 1, and its checkpoint store at nonce 2,
where the trading server will look for the store. It creates its deposit counter, `DepositInputs`,
at nonce 3. The deposit counter keeps a count and a running hash of the vault's deposits. The input
proof holds each checkpoint's count of deposits to that record.

Check that each is at the address that the vault names, and that the store holds the terms:

```shell
STORE=$(cast call $VAULT 'checkpointStore()(address)' --rpc-url $RPC)
cast compute-address $VAULT --nonce 2
echo $STORE
cast call $STORE 'stampTolerance()(uint64)' --rpc-url $RPC
cast call $STORE 'challengeWindow()(uint64)' --rpc-url $RPC
cast call $STORE 'youngCapBps()(uint16)' --rpc-url $RPC
cast call $STORE 'youngFor()(uint64)' --rpc-url $RPC
cast call $STORE 'holds()(address)' --rpc-url $RPC
cast call $STORE 'maxInterval()(uint64)' --rpc-url $RPC
cast compute-address $VAULT --nonce 1
cast call $VAULT 'exitVerifier()(address)' --rpc-url $RPC
cast compute-address $VAULT --nonce 3
cast call $VAULT 'depositInputs()(address)' --rpc-url $RPC
```

The first two commands print the same address. The next six print 900, 3600, 1000, 86400, `$HOLDS`
and 1048576. Each of the last two pairs of commands prints one address twice. The launch log's first
release writes checkpoints as `engine.checkpoint.v3` from its first one, so the launch vault posts
only to the store.

From the launch, a withdrawal or claim pays only against a settled checkpoint. A settled checkpoint
is past its window, and no challenge holds it or an earlier checkpoint. Withdrawals and distribution
claims against checkpoints younger than a day share the cap. Nothing changes the terms after
deployment.

Check the pairing that `setCustody` requires:

```shell
cast call $SCHEDULE 'registry()(address)' --rpc-url $RPC
cast call $SCHEDULE 'logHeads()(address)' --rpc-url $RPC
cast call $LOG_HEADS 'vault()(address)' --rpc-url $RPC
```

The commands print `$REGISTRY`, `$LOG_HEADS` and `$VAULT`. Check the governance record the schedule
created, which batch C fills:

```shell
cast call $SCHEDULE 'governanceRecord()(address)' --rpc-url $RPC
cast call $RECORD 'schedule()(address)' --rpc-url $RPC
cast call $RECORD 'vault()(address)' --rpc-url $RPC
```

The commands print `$RECORD`, `$SCHEDULE` and `$VAULT`. Check the standby check that the schedule
created, and the lineage that the standby check created. The lineage permanently records the key
that vouched for each standby key. The schedule never promotes a standby key when a key in its chain
of vouches was the signing key of a struck signer epoch.

```shell
CHECK=$(cast call $SCHEDULE 'standbyCheck()(address)' --rpc-url $RPC)
cast call $CHECK 'schedule()(address)' --rpc-url $RPC
LINEAGE=$(cast call $CHECK 'lineage()(address)' --rpc-url $RPC)
cast call $LINEAGE 'check()(address)' --rpc-url $RPC
cast call $LINEAGE 'store()(address)' --rpc-url $RPC
cast call $LINEAGE 'MAX_DEPTH()(uint8)' --rpc-url $RPC
```

The commands print `$SCHEDULE`, `$CHECK`, `$STORE` and `4`. The last value is the largest number of
standby keys that one chain of vouches may hold, `max_depth` in `[standby_lineage]` of
[production-deployment.toml](production-deployment.toml). If any prints another value, deploy the
schedule, and the parameter vote that names it, again.

Check the launch vault's signer pair and verifier too:

```shell
cast call $VAULT 'checkpointSigner()(address)' --rpc-url $RPC
cast call $VAULT 'checkpointSignerPq()(bytes32)' --rpc-url $RPC
cast call $VAULT 'pqVerifier()(address)' --rpc-url $RPC
```

The commands print `$PLACEHOLDER`, `$PLACEHOLDER_PQ` and `$PQ_VERIFIER`. If any prints another
value, deploy the launch vault again.

Check that the vault names the launch fault proof and input proof, which must have deployed at
their planned addresses. Check also that the input proof holds the allowed lag, and that both
contracts hold the share for an appeal:

```shell
cast call $VAULT 'isDisputeContract(address)(bool)' $FAULT_PROOF --rpc-url $RPC
cast call $FAULT_PROOF 'vault()(address)' --rpc-url $RPC
cast call $VAULT 'isDisputeContract(address)(bool)' $INPUT_PROOF --rpc-url $RPC
cast call $INPUT_PROOF 'vault()(address)' --rpc-url $RPC
cast call $INPUT_PROOF 'allowedLag()(uint64)' --rpc-url $RPC
cast call $FAULT_PROOF 'bondBurnBps()(uint16)' --rpc-url $RPC
cast call $INPUT_PROOF 'bondBurnBps()(uint16)' --rpc-url $RPC
```

The first and third commands print `true`, and the second and fourth print `$VAULT`. The fifth
prints `43200`, the `[input_proof]` value in
[production-deployment.toml](production-deployment.toml). The last two print `5000`, the
`[bond_burn]` value there.

The vault's list is fixed at deployment, and only the timelock can add to it later. If either
contract is at another address, deploy the launch vault, and the contracts that name it, again. If
either contract prints another share, do the same. The share is fixed for the contract's life, and
nothing removes a dispute contract once the vault names it.

Check the holds and the availability contract with the checks that
[Deploy the holds and availability challenges](deploy-and-rollback.md#deploy-the-holds-and-availability-challenges)
lists. If either is at another address, or the availability contract prints another share, deploy
the launch vault again.

Check that the bond escrow names the launch vault and real
USDC, with the checks that [Deploy the bond escrow](deploy-and-rollback.md#deploy-the-bond-escrow)
lists:

```shell
cast call $BOND_ESCROW 'vault()(address)' --rpc-url $RPC
cast call $BOND_ESCROW 'usdc()(address)' --rpc-url $RPC
cast call $VAULT 'usdc()(address)' --rpc-url $RPC
```

The first command prints `$VAULT`, and the other two print the same token. If either differs, deploy
the escrow again.

Check the appeal contract with the checks that
[Deploy the appeal contract](deploy-and-rollback.md#deploy-the-appeal-contract) lists. If it is at
another address, deploy the launch vault again.

Check the replay dispute game with the checks that
[Deploy the replay dispute game](deploy-and-rollback.md#deploy-the-replay-dispute-game) lists. The
last of them prints `false`, because the launch vault does not name the game.

**Changes the live system.** The owner approves each deployment.

**If it fails:** deploy the contract again. Nothing refers to these contracts yet.

### 4. Prepare the launch release

Prepare the launch release no later than T0 − 3 days, as
[Prepare a release](deploy-and-rollback.md#prepare-a-release) describes. Its configuration names the
launch contracts from step 3 and the kept registry, staking contract, minter and seed receiver.

The configuration names the launch input proof in `[checkpoints] input_proof`, set to
`$INPUT_PROOF`. The trading server then holds back any checkpoint that the input proof could strike.
The configuration's genesis initialises staking in `[genesis.staking]`, and it carries the alpha's
state:

```toml
[genesis.carry]
vault = "0x..."            # $ALPHA_VAULT
file = "/data/carry.json"  # the carry file that step 9 writes
```

Name the availability contract and the trading server's publishing relayer, a funded account apart
from the checkpoint and log-head relayers and the liveness caller:

```toml
[availability]
contract = "0x..."         # $AVAILABILITY
relayer = "0x..."          # the publishing relayer the checkpoint endpoint funds
```

Name the price vote too, so the trading server raises `price_challenged` while a price challenge
holds one of its checkpoints:

```toml
[price_vote]
contract = "0x..."         # $PRICE_VOTE
```

Set `[custody.evm.staking]`'s `deployment_block` to the block in which the registry deployed the
staking contract, from which the launch trading server mirrors the stakes again. The block is the
deployment transaction's, and the staking contract has no code before it:

```shell
cast code $STAKING --block <block - 1> --rpc-url $RPC
cast code $STAKING --block <block> --rpc-url $RPC
```

The first command prints `0x`, and the second the contract's code. A configuration that names
`[genesis.carry]` without `deployment_block` does not load.

The launch trading server reads the staking contract's logs for every block from
`deployment_block` to the alpha's frontier. Every custody provider must therefore serve
`eth_getLogs` and block headers back to that block. A provider that prunes history older than the
alpha has run fails the catch-up. Check before the move that each provider serves them:

```shell
cast logs --from-block <block> --to-block <block + 999> --address $STAKING --rpc-url <each provider>
```

The command prints the events in that range, or nothing if there are none. A provider that has
pruned the range answers with an error. A provider that caps the range answers with an error naming
the cap.

- **Windows.** The trading server reads the range in windows of at most
  `custody.evm.max_block_range` blocks, 1,000 in the release configurations. It reads one window
  after another, with no wait between them.
- **A provider's cap.** A provider that refuses a window of that size makes the server halve it. A
  provider with a small cap therefore lengthens the catch-up in proportion.
- **The length.** Arbitrum One produces about four blocks a second. A month of the alpha is
  therefore about 10 million blocks, or 10,000 windows.
- **The time.** Each window costs the provider about as many calls as one ordinary poll, which the
  RPC budget counts. The estimate is a second or two a window. The catch-up therefore takes about
  three to six hours for a month, and in proportion for any other length. Time it on the first
  windows, and adjust.

Set `[genesis.staking]`'s `start_ms` after the latest time the launch log's genesis can run: step
11's D, plus a margin that covers step 8's three-day fallback. The engine refuses a staking start
before the genesis's own timestamp. The start refuses, with `carry_refused` and before anything is
written, a carry that it would run after `start_ms`.

The configuration does not pin the carry file by hash. The launch log's own checks fix the carried
values from the alpha's root, and the trading server reads that root from the alpha vault. The
timelock can therefore approve the release before the alpha freezes. Ship the console release that
pins the launch release, and shows only the launch contracts.

**Approval:** the owner.

**If it fails:** prepare the release again.

### 5. Schedule batches A, B and C

At T0 − 3 days, schedule three batches, as
[Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch)
describes, each with a salt of its own. Each batch can be cancelled until it runs. A batch that
reverts on a condition stays ready, and runs once the condition holds.

Batch A stops the alpha's deposits and turns rotation off:

```shell
TARGETS="[$ALPHA_VAULT,$REGISTRY]"
VALUES="[0,0]"
PAYLOADS="[$(cast calldata 'setPauses(bool,bool)' true false),$(cast calldata 'setRotation(bool)' false)]"
```

Batch B moves custody, minting and the operator to the launch vault, in this order. `setCustody`
reverts with `TurnsPending` until the alpha's drawn turns have ended, and `setVault` on the minter
reverts with `SignerLive` until the alpha's signer is retired.

```shell
TARGETS="[$REGISTRY,$VAULT,$MINTER,$REGISTRY]"
VALUES="[0,0,0,0]"
PAYLOADS="[$(cast calldata 'setCustody(address,address)' $VAULT $SCHEDULE),$(cast calldata 'setRegistry(address)' $REGISTRY),$(cast calldata 'setVault(address)' $VAULT),$(cast calldata 'installOperator(address,address,bytes32,bytes,bytes32)' $CANDIDATE $ADMIN_KEY $ADMIN_PQ_KEY_ID $DIGEST $CONFIG_HASH)]"
```

Batch C names the launch release on the launch vault, and records the release's guest program, as
[Record the release's guest](deploy-and-rollback.md#record-the-releases-guest) describes. It also
records the launch `ParameterVote` and `FaultProof` in the launch schedule's governance record,
once and for good, as step 8 of
[Deploy the rotation contracts](deploy-and-rollback.md#deploy-the-rotation-contracts) describes:

```shell
PROGRAMS=$(cast call $REGISTRY 'releasePrograms()(address)' --rpc-url $RPC)
TARGETS="[$VAULT,$PROGRAMS,$RECORD]"
VALUES="[0,0,0]"
PAYLOADS="[$(cast calldata 'setCurrentRelease(bytes,bytes32)' $DIGEST $CONFIG_HASH),$(cast calldata 'recordProgram(bytes,bytes32,bytes32)' $DIGEST $CONFIG_HASH $PROGRAM),$(cast calldata 'setGovernanceContracts(address,address)' $VOTE $FAULT_PROOF)]"
```

**Changes the live system.** The owner approves each batch, and the multisig signs it.

**If it fails:** cancel the batch and schedule it again. Nothing has run.

## Stop the alpha

### 6. Run A and C, boot the launch trading server, and schedule D

At T0, run batches A and C.

**Changes the live system.** The owner approves each execution.

```shell
cast call $ALPHA_VAULT 'depositsPaused()(bool)' --rpc-url $RPC
cast call $REGISTRY 'rotationSwitch()(bool)' --rpc-url $RPC
cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
cast call $PROGRAMS 'programOf(bytes32)(bytes32)' $(cast call $VAULT 'currentRelease()(bytes32)' --rpc-url $RPC) --rpc-url $RPC
cast call $RECORD 'vote()(address)' --rpc-url $RPC
cast call $RECORD 'faultProof()(address)' --rpc-url $RPC
```

The first command prints `true`, the second prints `false`, the third prints the launch release's
id, `cast keccak $(cast concat-hex $DIGEST $CONFIG_HASH)`, the fourth prints `$PROGRAM`, and the
last two print `$VOTE` and `$FAULT_PROOF`. The alpha mirrors rotation's
switch once the block is `finalized`. The turns already drawn keep naming the alpha's operator for
about two more days. The alpha's checkpoints, withdrawals and claims continue.

Boot the launch trading server with new keys, deliver its secrets and verify its attestation, as
steps 2 to 4 of [First deployment](deploy-and-rollback.md#first-deployment) describe. It serves only
its attestation, and its serial console shows `signer_unregistered`. Then deploy and check its
ML-DSA key's blob and schedule D, the launch vault's `setSigner($SIGNER, $PQ_KEY_ID)`, as
[Install a signer's ML-DSA key](reference.md#install-a-signers-ml-dsa-key) describes.

**Changes the live system.** The owner approves the boot and the blob's deployment, and the owner
and the multisig approve D.

**If it fails:** boot the launch trading server again. D can be
cancelled until it runs.

### 7. Freeze the alpha

Freeze the alpha within its last drawn turn. Find when the drawn turns end, and the trading server
that holds the turn now:

```shell
cast call $ALPHA_SCHEDULE 'turnsRunUntil()(uint64)' --rpc-url $RPC
curl -sf $ALPHA_API/v1/operator | jq .
```

First put an empty file named `frozen` on the data disk of every other alpha member, and restart
each. A member that is promoted or skipped to while the turn's trading server restarts then serves
frozen too.

Then restart the turn's trading server with `engine run --frozen`. Stop its virtual machine, put the
`frozen` file on its data disk, and start it again.

A frozen trading server admits no client request. It keeps timestamping prices, mirroring the chain
and posting checkpoints on its usual pacing, and its reads and stream are unchanged.

**Changes the live system.** The owner approves the restart.

```shell
curl -s -o /dev/null -w '%{http_code}\n' -X POST $ALPHA_API/v1/orders
```

The command prints `503`. If it prints anything else, the trading server serving the alpha's API
is not frozen: find it with `/v1/operator`, put the `frozen` file on its data disk and restart it.

Then check, after each checkpoint that the alpha vault accepts, whether a carry from it would pass.
Run the check on a copy of the alpha's log that holds the alpha vault's newest checkpoint. A
following member's copy, taken as [Running as a standby](standby.md) shows, will do. The archive
does not serve the segment still being written.

With `archive.local_window`, as the alpha's release sets, the copy lacks its oldest segments.

- Each `engine carry` of the copy below takes `--archive-config <alpha config>`, the alpha trading
  server's configuration.
- The `engine replay` with `--carry-source` takes `--carry-source-archive-config <alpha config>`.
- Either option first puts the segments back into the copy from the alpha's bucket. The copy
  therefore needs room for the whole log
  ([Keep a window of the log on the host](log-archive.md#keep-a-window-of-the-log-on-the-host)).

```shell
S=$(cast call $ALPHA_VAULT 'latestSeq()(uint64)' --rpc-url $RPC)
$ENGINE carry --log <alpha log copy> --seq $S --check --archive-config <alpha config>
```

`<alpha log copy>` is that copy's log directory. The command exits with status 0 when a carry from
the checkpoint at `$S` would pass. Otherwise it exits non-zero and names the first refusal:

- **Results in the open emission period.** A working order, a take profit, a stop loss or a
  close-out was executed in the current ten-minute period. Check again after the next accepted
  checkpoint.
- **Rotation is on.** Batch A's block is not yet `finalized`, or the alpha has not yet mirrored it.
  Check again after the next accepted checkpoint.
- **The staking mirror's frontier misses a block.** The alpha has mirrored an event from a block
  that its completed scan has not passed. Check again after the next accepted checkpoint.
- **An award proposal waits to apply.** A carry would lose it, so the check refuses until the award
  applies, seven days after the alpha logged its vote. Keep the alpha frozen and running, and check
  again after the next checkpoint the alpha vault accepts once the award has applied. If the alpha's
  drawn turns end first, install the alpha's operator again, as **If it fails** describes.
- **The alpha's protocol version is below V90.** Step 2 is not done. Stop, and finish step 2.
- **Senior notes are held.** A carry would lose them, so the check refuses while any holding or
  queued redemption remains. The notes start closed, and stay empty unless a vote opened them on
  the alpha.

  If a vote opened the notes, nothing that the operator signs can close a holding. A vote must set
  k to zero, where k is the limit on the notes' claims as a multiple of the junior equity. Every
  holder must then redeem and be paid. That takes at least the redemption
  notice, so plan the move that far ahead. A holder who never redeems holds up the move. The alpha
  vault's exit is then the only way to pay that holder.

**If it fails:** restart the alpha's trading server without the `frozen` file. Nothing on chain has
changed. If the drawn turns run out before the alpha freezes, install the alpha's operator again
with the timelock's fallback, as
[Rotation off and failed operators](operator-candidate.md#rotation-off-and-failed-operators)
describes. Use a release whose configuration sets `operator.rotation_enabled = false`.

### 8. Retire the alpha's signer

Once the check in step 7 passes, stop the virtual machine of the alpha's trading server, and of
every member. No checkpoint past the one checked can then reach the vault.

A checkpoint posted just before the stop can still land. Wait until the alpha's checkpoint relayer,
`checkpoints.relayer` in its configuration, has nothing pending. Also wait until the vault's latest
checkpoint is `finalized`:

```shell
cast nonce <relayer> --block pending --rpc-url $RPC
cast nonce <relayer> --block latest --rpc-url $RPC
S=$(cast call $ALPHA_VAULT 'latestSeq()(uint64)' --block finalized --rpc-url $RPC)
cast call $ALPHA_VAULT 'latestSeq()(uint64)' --rpc-url $RPC
$ENGINE carry --log <alpha log copy> --seq $S --check --archive-config <alpha config>
```

The first two commands print the same number, and the next two the same sequence number, `$S`.
The check runs at `$S` as step 7's does, on a copy that holds that checkpoint, such as the stopped
trading server's log.

If the check fails, start the alpha's trading servers again, frozen. Check again after the next
accepted checkpoint, as step 7 describes. Nothing on chain has changed.

Once the alpha's drawn turns have ended, its trading servers start again only as
[Restore the alpha](#restore-the-alpha) describes. Leave time for this within the last turn.

Once the check passes at `$S`, the guardian retires the alpha's signer.

**Changes the live system.** The owner and the guardian multisig approve the retirement.

```shell
cast send $ALPHA_VAULT 'retireSigner()' --rpc-url $RPC --account <guardian>
cast call $ALPHA_VAULT 'checkpointSigner()(address)' --rpc-url $RPC
cast call $ALPHA_VAULT 'latestSeq()(uint64)' --rpc-url $RPC
```

The second command prints the zero address, and the third prints `$S`, the alpha's final checkpoint,
from which the launch log carries. The alpha vault now refuses checkpoints, withdrawals and claims,
and MONKEY claims pause until step 11.

**If it fails:** if the guardian has not retired the signer, start the alpha's trading servers again
without the `frozen` file, which undoes step 7. If the move is abandoned once the signer is retired,
follow [Restore the alpha](#restore-the-alpha). If the retirement is delayed past the
`[genesis.staking]` start's margin that step 4 set, the launch release must be prepared again with a
later start, or its genesis is refused.

### 9. Build the carry

Build the carry file from the alpha's log at `$S`:

```shell
$ENGINE carry --log <alpha log copy> --seq $S --out carry.json --archive-config <alpha config>
```

The command replays the log to its checkpoint at `$S`, and checks the checkpoint's root. It writes
`carry.json`, and prints the totals and the file's SHA-256.

The command refuses to overwrite `carry.json`. It refuses a carry over 1 GiB, about 700,000
entitlements, which the launch trading server reads into memory at its start. The stakes add
nothing to the file, however many there are.

The totals name the accounts that hold an entitlement, the MONKEY entitled, the alpha's total
staked, which the launch log mirrors again, and the number of awards. The owner reviews them. The
file and its totals are published with the launch, so that anyone can see what each alpha account
carries:

```shell
jq -r '.parts[] | select(.part == "entitlements") | .entries[] | "\(.account) \(.amount)"' carry.json > entitlements.txt
```

Then put the file where the launch configuration's `[genesis.carry] file` names it:

1. Stop the launch trading server's virtual machine.
2. Copy `carry.json` to `/data/carry.json` on its data disk.
3. Put an empty file named `frozen` beside it.
4. Start it again without a `new-key` file.

It opens the keys that it sealed in step 6, and it still serves only its attestation. The `frozen`
file stays until step 15.

**Changes the live system.** The owner approves the totals, and the restart.

**If it fails:** if the tool refuses, follow [Restore the alpha](#restore-the-alpha).

## Start the launch log

### 10. Run B

Run batch B once the alpha's drawn turns have ended and its signer is retired:

```shell
cast call $ALPHA_SCHEDULE 'turnsRunUntil()(uint64)' --rpc-url $RPC
cast block latest --field timestamp --rpc-url $RPC
cast call $ALPHA_VAULT 'checkpointSigner()(address)' --rpc-url $RPC
```

The first value is no later than the second, and the third command prints the zero address.

**Changes the live system.** The owner approved the execution when the batch was scheduled.

```shell
cast call $REGISTRY 'vault()(address)' --rpc-url $RPC
cast call $REGISTRY 'schedule()(address)' --rpc-url $RPC
cast call $MINTER 'vault()(address)' --rpc-url $RPC
cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC
```

The commands print `$VAULT`, `$SCHEDULE`, `$VAULT`, and the launch operator with `$ADMIN_KEY`.

**If it fails:** a batch that reverted on a condition runs again once the condition holds. To undo
B before step 11, follow [Restore the alpha](#restore-the-alpha).

### 11. Run D

At about T0 + 3 days, run D. Once its block is `finalized`, the launch trading server is
registered. Before its genesis, it reads the chain at a `finalized` block through the custody
providers, and holds under the Warning `carry_waiting` until all of these hold:

- the alpha vault's signer is retired, and it holds a checkpoint;
- the registry follows the launch vault, and rotation's switch is off;
- the registry's current operator has the configuration's operator key;
- `MonkeyMinter` follows the launch vault;
- the carry file is at `[genesis.carry] file`.

At every read, before it waits, the trading server checks three addresses. A wrong address then
refuses at once, instead of waiting.

- The configuration's registry is the one that the alpha vault reads.
- The configuration's staking contract is the one that the registry deployed, whose events the
  alpha mirrored.
- The minter mints the token that the staking contract holds.

Once every condition holds, the trading server checks the carry itself:

- The carry file's source is the alpha vault's `latestSeq`, and its root there.
- The genesis with the carry applies in full.
- The carried emission schedule has the minter's budget and start.

The trading server sequences its genesis with the carry. Its custody watcher then mirrors the
staking contract's events again, from `deployment_block` to the point to which the alpha had
mirrored them. It reads one window after another, with no wait between them. No distribution epoch
closes until it reaches that point with the alpha's total staked. The catch-up takes hours, as step
4 estimates. `/v1/monkey` shows how far it has read.

The trading server signs no checkpoint until the catch-up ends, because its stakes trail the
staking contract's count of events until then. After 30 minutes, the Warning `checkpoint_withheld`
fires with cause `inputs`. The page is expected. It resolves with the first checkpoint, from which
carried MONKEY is claimable.

Until that checkpoint, the launch vault rejects deposits with `CheckpointsStale`, because it has
gone more than a day without a checkpoint.

**Changes the live system.** The owner approved the execution when D was scheduled.

```shell
curl -sf $API/v1/benchmarks | jq -r .protocol_version
curl -sf $API/v1/monkey | jq .emissions
curl -sf $API/v1/awards | jq .
curl -sf $API/v1/monkey | jq .staking
```

- The first command prints `v93`, or a later version.
- The second shows the alpha's emission schedule.
- The third lists the carried awards, with nothing paid.
- The fourth shows `remirror` while the stakes are mirrored again. It shows the alpha's point and
  total staked, the block read through, `read_through_block`, and the blocks left to the alpha's
  point, `blocks_left`. Both block values are `null` before the first window.
- Once the stakes are mirrored again, `remirror` is `null`, and `total_staked` is the total that
  `jq -r .totals.staked carry.json` prints.

**If it fails:** follow
[The carried genesis holds or is refused](#the-carried-genesis-holds-or-is-refused). Before any
deposit, the launch log can be abandoned and started fresh.

### 12. Verify the move

These checks only read.

1. Replay the launch log against the alpha's. Download the launch log as
   [Download the public log and verify it](reference.md#download-the-public-log-and-verify-it)
   shows, into `launch-archive`, and use the alpha log copy from step 9:

   ```shell
   $ENGINE replay --log launch-archive --carry-source <alpha log copy> --carry-source-archive-config <alpha config>
   ```

   After the usual replay, the command replays the alpha's log to the carried sequence number. It
   requires the alpha's checkpoint there to hold the carried root, signed by a checkpoint signer
   that the alpha's log names. It requires these to equal the alpha's state there:

   - the launch log's carried entitlements and emissions;
   - its awards, with nothing paid;
   - each account's stake, once the launch log has mirrored the stakes again.

   It also requires the replay to have applied every part. It passes only when it exits with status
   0 and its last line begins `carried from:`. Any other exit is a failure, whatever it printed
   before.

   The replay ties the carried root to the alpha's signed checkpoint, not to the chain. Compare it
   with the alpha vault's final checkpoint, `<seq>` being the sequence number that line names:

   ```shell
   cast call $ALPHA_VAULT 'latestSeq()(uint64)' --rpc-url $RPC
   cast call $ALPHA_VAULT 'checkpointRoots(uint64)(bytes32)' <seq> --rpc-url $RPC
   ```

   The first command prints `<seq>`, and the second prints the root that the line names.

2. Check a carried account's claim. When a carried account claims, read what the minter has minted
   to it:

   ```shell
   curl -sf $API/v1/accounts/<account>/emissions | jq -r .entitled
   cast call $MINTER 'emissionsClaimed(address)(uint256)' <account> --rpc-url $RPC
   ```

   `<account>` is an account in `entitlements.txt`. After its claim, the two values are equal.

3. Check that the stakes are mirrored again in full:

   ```shell
   curl -sf $API/v1/monkey | jq '.staking.remirror'
   ```

   The command prints `null`. The replay in check 1 has compared each account's stake with the
   alpha's.

Publish the results with the carry file.

### 13. Deposit house capital

Deposit the house's capital in real USDC with `depositToHouse`, as step 11 of
[First deployment](deploy-and-rollback.md#first-deployment) describes. The launch vault accepts the
deposit only once the launch trading server has posted its first checkpoint. That checkpoint follows
the end of the stakes' catch-up, after check 3 of step 12 prints `null`.

**Changes the live system.** The owner approves the deposit.

## Open to the public

### 14. Turn rotation back on

Members register standby keys with the launch schedule, as
[Register your standby key](operator-candidate.md#register-your-standby-key) describes. The timelock
approves each member's launch release.

- **Each member's configuration** names the launch operator's `[genesis.carry]` `vault` and
  `custody.evm.staking.deployment_block`, as
  [The candidate's configuration](operator-candidate.md#the-candidates-configuration) requires. So
  does every later release of the launch log, including an upgrade's.
- **A member whose configuration does not** raises `carry_refused`, and registers no standby key.
  It stops at its turn before it receives the keys. An upgrade's release stops before the handover
  completes.
- **A member needs no carry file.** Each member's data disk holds a `frozen` file, as the
  operator's does. A member promoted or taking a turn before step 15 then serves frozen too.

Check the release condition in
[Register the incumbent before rotation is turned on](operator-candidate.md#register-the-incumbent-before-rotation-is-turned-on).
Then the timelock calls `setRotation(true)` on the registry. The next election close adopts a
rotation set. Its turns run in the launch log once its seven-day notice has passed.

**Changes the live system.** The owner approves the call, and the multisig signs it.

### 15. Open to the public

Open to the public at least eight days after the launch log's first instruction. A rotation set
adopted after the move must first have waited out its notice, and its turns must run in the launch
log.

Before opening, check that the operator's watcher is running, as
[The operator's watcher](watcher.md#the-operators-watcher) describes. At least one `engine watch`
runs on a host apart from every trading server, and its config is published for others to run. It
has followed the launch log from its first instruction. It has raised no `watch_root_mismatch`,
`watch_head_mismatch`, `watch_head_forged` or `watch_replay_refused`.

Check that the owner's voter is running, as
[Price challenges](watcher.md#price-challenges) describes. At launch the owner's stake decides the
price votes, so a vote without the owner's voter can miss its quorum.

`engine vote` runs from the owner's staking key, with the Massive and Alpaca keys it reads history
with, beside the operator's watcher. Its log shows `the voter follows the price challenges`, and it
has raised no `vote_failed` for a `read` step.

**The voter's host holds the key that controls the owner's stake.** Anyone who reads that key can
vote the stake and unstake it. Keep the key file readable by the voter's user alone.

Check also that the publishing relayer, `availability.relayer`, is funded, as
[Availability challenges](feed-and-custody-failures.md#availability-challenges) describes:

```shell
cast balance <relayer> --rpc-url <checkpoint endpoint> --ether
```

The command prints the relayer's balance in ether, which should cover a few ranges' publication.

Remove the `frozen` file from the data disk of every launch member but the one that holds the turn,
and restart each. Then do the same for the turn's trading server, which `/v1/operator` names. Until
then, check that the launch log admits no client request:

```shell
curl -s -o /dev/null -w '%{http_code}\n' -X POST $API/v1/orders
```

The command prints `503` before the opening, and any other code once the turn's trading server has
restarted without the `frozen` file. Then announce the launch vault, and open deposits in the
console.

**Changes the live system.** The owner approves the opening and each restart.

**If it fails:** a trading server that still answers `503` holds the `frozen` file. Remove it and
restart that trading server.

## The carried genesis holds or is refused

Use this section when `carry_waiting` or `carry_refused` fires on the launch trading server.

- **`carry_waiting`** is a Warning. The trading server holds before its genesis, and the message
  names each condition from step 11 that does not yet hold. Nothing is written. A condition that
  waits on batch B, on the retirement of the alpha's signer or on the carry file resolves when you
  finish the step that it names. The alert resolves by itself once every condition holds.
- **Once the conditions hold,** the trading server reads the schedule's governance record again. A
  record that now names another vote or fault proof contract than the configuration raises
  `governance_record_mismatch`, and stops the server, as at any start.
- **`carry_refused`** is Critical. Nothing is written, and the trading server stops. It fires in
  these cases:
  - the configured registry is not the one that the alpha vault reads;
  - the configured staking contract is not the one that the registry deployed;
  - the configured minter mints another token than the staking contract holds;
  - the carry file's source is not the alpha vault's final checkpoint;
  - the file does not parse, or its totals are not what its parts carry;
  - the genesis with the carry does not apply in full, at the start's time or at the timestamp
    that it takes;
  - the carried emission schedule differs from the minter's budget or start.
- **A refusal at the timestamp,** such as a `[genesis.staking]` start that the hold ran past, needs
  a new release, as step 4 describes.
- **To recover,** build the file again from the alpha vault's `latestSeq` with step 9. Put it on the
  data disk, and start the trading server again.
- **If the configuration is wrong,** prepare a new release, which takes the timelock's three-day
  delay. Before any deposit, you may instead abandon the log. With the trading server stopped,
  remove `node.log_dir` and `history.dir`, and start again.
- **The stakes are not mirrored again.** After the genesis, `/v1/monkey` keeps `staking.remirror`
  set, and no distribution epoch closes.
  - `custody_chain_inconsistent` naming `custody.evm.staking.deployment_block` means that the
    configuration's block is after the staking contract's deployment. The mirror would miss the
    events before it. Prepare a new release with the block that step 4 finds, and abandon the log
    before any deposit.
  - `custody_chain_inconsistent` may say that the engine refused the staking frontier while the
    carried stakes are mirrored again. If its reason is that the stakes mirrored again sum to less
    than the alpha's total, a window missed an event. In that case, abandon the log before any
    deposit, and start again.

A trading server whose log has carried a genesis refuses to start under a configuration that names
another source vault, or another chain. A configuration that names `[genesis.carry]` likewise
refuses a log whose genesis carried nothing.

Start it under the configuration that the log was started with, as
[The trading server will not start](restart-and-recovery.md#the-trading-server-will-not-start)
describes.

## Restore the alpha

Use this section before the launch log's genesis in step 11, when the alpha must start again. That
applies once the guardian has retired its signer in step 8, or once its drawn turns have ended.

This section gives the alpha back its operator, its release and a signer. It takes the timelock's
delay twice. Start at once, because anyone may start the alpha vault's exit fourteen days after its
last checkpoint.

Once the alpha's drawn turns end, the alpha vault names no release, and the last turn's member
stays named. That lasts until the timelock installs an operator and names a release, as
[When no standby qualifies](standby.md#when-no-standby-qualifies) describes. Its trading servers
can open no keys until then.

`<alpha candidate>` and `<alpha admin key>` are the candidate and admin key of the release that the
alpha ran in step 7. `<alpha admin pq key id>` is the id of that admin key's ML-DSA-65 key.

The restored alpha runs a release of its own configuration, prepared as
[Prepare a release](deploy-and-rollback.md#prepare-a-release) describes.

- Its configuration sets `operator.rotation_enabled = false`. Once the installation has ended the
  drawn turns, a trading server whose configuration turns rotation on refuses to start.
- `<alpha digest>` is that release's launch measurement, and `<alpha config hash>` its
  configuration hash.

1. If batch B ran, the guardian retires the launch vault's placeholder signer, which `setCustody`
   and `setVault` require before they leave the launch vault:

   ```shell
   cast send $VAULT 'retireSigner()' --rpc-url $RPC --account <guardian>
   ```

   **Changes the live system.** The owner and the guardian multisig approve the retirement.

2. Schedule one batch with the pattern in
   [Calling several contracts in one timelock batch](reference.md#calling-several-contracts-in-one-timelock-batch).
   If batch B ran, it calls these, in this order:

   ```shell
   PROGRAMS=$(cast call $REGISTRY 'releasePrograms()(address)' --rpc-url $RPC)
   TARGETS="[$REGISTRY,$REGISTRY,$ALPHA_VAULT,$PROGRAMS,$MINTER]"
   VALUES="[0,0,0,0,0]"
   PAYLOADS="[$(cast calldata 'setCustody(address,address)' $ALPHA_VAULT $ALPHA_SCHEDULE),$(cast calldata \
     'installOperator(address,address,bytes32,bytes,bytes32)' <alpha candidate> <alpha admin key> \
     <alpha admin pq key id> <alpha digest> <alpha config hash>),$(cast calldata 'setCurrentRelease(bytes,bytes32)' <alpha digest> <alpha config hash>),$(cast \
     calldata 'recordProgram(bytes,bytes32,bytes32)' <alpha digest> <alpha config hash> <alpha program>),$(cast \
     calldata 'setVault(address)' $ALPHA_VAULT)]"
   ```

   `<alpha program>` is the program hash that the alpha release manifest's `[guest]` table names. The
   `recordProgram` call changes nothing when the release already has its program, so it is safe to
   include, as [Record the release's guest](deploy-and-rollback.md#record-the-releases-guest)
   describes.

   If B has not run, leave out the first and the last call. Execute the batch once the alpha's drawn
   turns have ended: before then, `installOperator` reverts with `TurnsPending`.

   **Changes the live system.** The owner approves the batch, and the multisig signs it.

   ```shell
   cast call $REGISTRY 'operatorInEffect()((address,address,bytes32,bytes32,uint64))' --rpc-url $RPC
   cast call $ALPHA_VAULT 'currentRelease()(bytes32)' --rpc-url $RPC
   cast call $MINTER 'vault()(address)' --rpc-url $RPC
   cast call $PROGRAMS 'programOf(bytes32)(bytes32)' $(cast keccak $(cast concat-hex <alpha digest> <alpha config hash>)) --rpc-url $RPC
   ```

   The first command names `<alpha admin key>`, and its fourth field, the release, equals the second
   command's output. The third command prints `$ALPHA_VAULT`, and the fourth prints `<alpha program>`.

3. The alpha's restored release runs in a new generation. Boot its trading server with `new-key`,
   and verify its attestation. Deploy its ML-DSA-65 key's blob. Then have the timelock call
   `setSigner` on the alpha vault with its new signer pair, as step 4 of
   [When no standby qualifies](standby.md#when-no-standby-qualifies) describes.

   Its trading servers start without the `frozen` file, which undoes step 7. Checkpoints,
   withdrawals and claims resume on the alpha vault in a new signer epoch.

   **Changes the live system.** The owner approves the boot and the contract call.

## After the move

- **Keep the alpha's log published.** Publish its whole log, the active segment included, once the
  alpha's trading server stops, and keep it in at least two stores. Anyone who verifies the launch
  log replays it with `--carry-source`.
- **Keep the alpha's last segments.** The alpha's log stops at the move. Its last range of 10,000
  sequence numbers therefore never fills, and never goes up to the archive's bucket as a range.
  - Its commands through the alpha's final checkpoint are in the bucket, in that checkpoint's tail.
    `engine replay` and `engine exit-proof` read the log from there, through the vault's latest
    checkpoint.
  - The segment files after the last whole range, and any command after the final checkpoint, are
    only on the alpha's hosts and in the copies that you publish.
  - With `archive.local_window`, a host never removes a segment that holds a sequence number of a
    range that the bucket does not hold, tails aside. Each alpha host therefore keeps those segments
    however old they get.
  - Keep at least one alpha host's log directory, or a checked copy of those segments with the
    alpha's `manifest.jsonl`.
- **The alpha vault's exit stays open to anyone.** Fourteen days after the alpha's final
  checkpoint, anyone may start the alpha vault's exit, which pays mock USDC only. It cannot mint
  MONKEY, and nothing it pays reaches the launch vault.
- **The alpha's contracts stay callable.** Once rotation is on, anyone can draw turns on the alpha's
  schedule, and its rotation set can vote on the alpha's `ParameterVote`. The launch trading server
  mirrors neither.

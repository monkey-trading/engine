<!-- prose-check -->
# Contracts

This Foundry project holds monkeytrading's Solidity contracts. They hold traders' USDC collateral,
mint the MONKEY token, pay MONKEY stakers their USDC distributions and choose the operator.

The trading server runs inside an enclave, which is a virtual machine whose memory the host machine
can neither read nor change. The operator runs the enclave's host, and holds the admin key that
signs the operator's administrative instructions to the trading server. The engine is the server's
state machine, and it keeps the trading balances and the withdrawal queue. The vault on Arbitrum One
holds every account's collateral as USDC, and it is not upgradeable.

At regular intervals, the enclave posts a checkpoint to the vault's checkpoint store. A checkpoint
commits to the state root, which is a fingerprint of the engine's whole state. A payment proven
against a checkpoint carries a Merkle proof that the state root holds its withdrawal approval, or
the account's running total of USDC distributions or MONKEY emissions. The store accepts only a
checkpoint that [extends the latest one](../docs/security-model.md#checks-against-the-vault).

The vault records the signing key pair that it accepts. The pair is an ECDSA key and an ML-DSA-65
key, and ML-DSA-65 is a post-quantum signature scheme. The enclave signs each checkpoint and
withdrawal with both keys, which this project calls a hybrid signature. The store accepts a
checkpoint only when both signatures come from that pair, and the vault applies the same check to a
withdrawal.

The trading server publishes every instruction that it processes in a public log. A watcher replays
that log, applying its instructions again in order, and checks each checkpoint against the state
roots it rebuilds. Nothing proven against a checkpoint is paid during its
[challenge window](../docs/security-model.md#the-challenge-window-and-the-cap), which is 60 minutes
at launch. A watcher therefore has time to have a false checkpoint stopped.

A watcher that cannot get a checkpoint's instructions can also challenge them. The challenge holds
the checkpoint until they are published on chain, as
[Holds and availability challenges](../docs/security-model.md#holds-and-availability-challenges)
describes.

Anyone can also challenge a price that one of a checkpoint's instructions used. That challenge holds
the checkpoint while MONKEY stakers vote on the price. At launch, the vote takes 24 hours, as
[Price challenges](../docs/security-model.md#price-challenges) describes. A held checkpoint pays
nothing, and neither does any later checkpoint.

A challenge that succeeds strikes the checkpoint's signing key. The store then refuses that key's
checkpoints that are not yet settled, whether still inside their window or held, and every later
checkpoint. The vault retires the key and pauses payments until a checkpoint of the next key is
settled.

To limit what a false checkpoint can pay out in its first day, withdrawals and distribution claims
against checkpoints younger than a day share a cap. At launch, the cap is a tenth of the vault's
USDC per rolling 24 hours, and each payment counts against it for 24 to 25 hours. The vault rejects
a payment past the cap until its checkpoint is a day old.

The exit lets every account recover its funds if checkpoints stop. The exit period is 14 days at
launch. Anyone can start the exit once the exit period has passed since the posting of the latest
checkpoint whose challenge window has ended.

The exit pays each account what the latest settled checkpoint shows that the vault owes it, as
[The exit](../docs/security-model.md#the-exit) describes. A settled checkpoint is past its challenge
window, and no challenge holds it or an earlier checkpoint.

While operator rotation is on, the members of a rotation set take daily turns as the operator. A
rotation set is a set of candidates weighted by their votes, as [Governance](#governance) describes.
Test deployments of the contracts exist on Arbitrum Sepolia. `SeedRelay`, which carries the random
seed for each daily turn from Ethereum, has a test deployment on Ethereum Sepolia. No contract is
deployed on a mainnet or holds real funds yet.

## Usage

| Contract | Call | What it does |
| --- | --- | --- |
| `Vault` | `deposit`, `depositFor` | The vault takes a deposit of 10 to 1,000,000,000 USDC for the caller's account, or for a named one. **The account must sign with its own key, or be a registered sub-account of an account that does. A balance credited to any other contract account can be recovered only through the exit, so a contract wallet deposits with `depositFor`.** |
| `Vault` | `withdraw`, `claimDistribution` | The vault pays a withdrawal that the enclave signed, or an account's distribution, proven against a checkpoint. |
| `Vault` | `latestSeq`, `latestRoot` | The vault reads out the latest checkpoint that the store has accepted. |
| `Vault` | `startExit`, `registerExit`, `claimExit` | Anyone starts the exit and registers an account's claim. The vault pays the claim once the period for registering claims has closed. |
| `Vault` | `refundDeposit` | Once the exit has started, the vault refunds a deposit that the exit's checkpoint does not hold, as [The exit](../docs/security-model.md#the-exit) lists. |
| `ExitVerifier` | `previewClaim` | The verifier calculates the amount that an account could register as its exit claim, without registering anything. |
| `MonkeyMinter` | `claimEmissions` | The minter mints the part of an account's proven MONKEY entitlement that it has not yet minted to that account. |
| `Availability` | `challenge`, `publish`, `strike`, `close` | Anyone challenges a range of a checkpoint's instructions that it cannot get, which holds the checkpoint, and anyone answers by publishing the range. A challenge left unanswered at its deadline strikes the checkpoint's signer epoch. |
| `PriceVote` | `challenge`, `commit`, `reveal`, `resolve`, `close`, `settle`, `claim` | Anyone challenges a price that one of a checkpoint's instructions used. The challenge holds the checkpoint. MONKEY stakers vote on whether the price was outside its tolerance. A vote that finds it outside strikes the checkpoint's signing key. Voters on the losing side lose part of their stake to the voters on the winning side. |
| `Staking` | `stake`, `delegate`, `startUnstake`, `completeUnstake` | A staker stakes MONKEY, delegates the stake's votes to operator candidates, and unstakes it after the cooldown. |
| `Sp1StepVerifier` | `open`, `advance`, `query`, `verified` | A replay dispute opens a session to verify a proof of one step of the engine. The SP1 zero-knowledge virtual machine makes that proof. Anyone submits the proof's parts and its queries, in many transactions. The tests' proof takes 69. A run is a sequence of those transactions from the session's start, each continuing from the state that the one before it gave. The session is verified once one run passes every check, and `verified` answers true only to the session's opener, though the outcome is public. |

For example, a watcher reads the latest checkpoint that a vault holds with `cast`, which comes with
Foundry:

```shell
cast call <vault> 'latestSeq()(uint64)' --rpc-url <rpc-url>
cast call <vault> 'latestRoot()(bytes32)' --rpc-url <rpc-url>
```

`<vault>` is a deployed vault's address, such as the test vault that `config/release/staging.toml`
names. `<rpc-url>` is an RPC endpoint for its chain. The first call prints the sequence number of
the last instruction that the checkpoint covers, and the second prints its 32-byte state root.
[The vault's checkpoints](../docs/verifying.md#the-vaults-checkpoints) describes a watcher's checks.

| Deployment page | What it covers |
| --- | --- |
| [Deploy the contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) | It gives the order in which the timelock, the ML-DSA-65 verifier and the vault are deployed, and the checks that the vault's constructor makes. |
| [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key) | It describes how to deploy a signing key's expanded ML-DSA-65 public key, and check it, before the timelock installs the pair. |
| [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts) | It gives the order of `LogHeads`, `SeedReceiver`, `SeedRelay`, `OperatorSchedule`, `ParameterVote` and `FaultProof`. |
| [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) | It gives the order in which `SeedReceiver`, `SeedRelay` and `OperatorSchedule` are deployed. |
| [`production-deployment.toml`](../ops/runbooks/production-deployment.toml) | It holds the launch values of the constructors, and of the operator's initialisation of emissions and staking. |
| [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) | It covers registering as a candidate, elections and daily turns. |
| [`scripts/`](../scripts/) | Its development scenarios that run on Anvil deploy these contracts to a local chain, and drive them with the trading server. |

## Layout

| Part | Contents |
| --- | --- |
| [`src/`](src/) | It holds the contracts. Each contract's NatSpec comments document its rules, its events and the reasons it reverts. |
| `src/`, custody | [`Vault`](src/Vault.sol) holds the collateral, and [`CheckpointStore`](src/CheckpointStore.sol) records its checkpoints. [`ExitVerifier`](src/ExitVerifier.sol) checks every proof that the vault pays on, with its [`StateTree`](src/StateTree.sol) library, and values the exit's claims. |
| `src/`, signatures | [`PqVerifier`](src/PqVerifier.sol) checks the ML-DSA-65 half of a hybrid signature, through the vendored verifier in `src/pq/`. |
| `src/`, MONKEY | [`MonkeyMinter`](src/MonkeyMinter.sol) is the token's only minter, and [`MonkeyToken`](src/MonkeyToken.sol) is the capped token. |
| `src/`, staking and disputes | [`Staking`](src/Staking.sol) holds staked MONKEY, [`BondEscrow`](src/BondEscrow.sol) holds the bonds that challenges of checkpoints post, and [`FaultProof`](src/FaultProof.sol) proves that an enclave signed two different histories of the log. [`CheckpointHolds`](src/CheckpointHolds.sol) records which checkpoints a dispute holds. [`Availability`](src/Availability.sol) takes challenges of instructions that a challenger cannot get. [`PriceVote`](src/PriceVote.sol) takes challenges of the prices that the instructions used. MONKEY stakers decide each price challenge by a vote. |
| `src/`, operator choice | [`OperatorRegistry`](src/OperatorRegistry.sol) registers candidates and names the operator, with [`RegistrationCheck`](src/RegistrationCheck.sol), [`TurnHolding`](src/TurnHolding.sol), [`RegistryLens`](src/RegistryLens.sol) and [`InputRecords`](src/InputRecords.sol). Its [`ReleasePrograms`](src/ReleasePrograms.sol) holds the program hash of each release's replay dispute guest, which the timelock records once. |
| `src/`, daily turns | [`OperatorSchedule`](src/OperatorSchedule.sol) draws the turns and runs the liveness rule, with [`StandbyCheck`](src/StandbyCheck.sol), [`StandbyLineage`](src/StandbyLineage.sol), [`LogHeads`](src/LogHeads.sol), [`ParameterVote`](src/ParameterVote.sol) and [`GovernanceRecord`](src/GovernanceRecord.sol). |
| `src/`, seeds | [`SeedSchedule`](src/SeedSchedule.sol), [`SeedRelay`](src/SeedRelay.sol) on Ethereum and [`SeedReceiver`](src/SeedReceiver.sol) give each turn's draw its random seed. |
| `src/`, sub-accounts | [`SubAccountFactory`](src/SubAccountFactory.sol) deploys a trader's sub-account, a [`SubAccount`](src/SubAccount.sol) clone that pays only its owner. |
| `src/`, Arbitrum | [`ArbSys`](src/ArbSys.sol) is the interface to Arbitrum's system contract. |
| `src/sp1/` | [`Sp1StepVerifier`](src/sp1/Sp1StepVerifier.sol) verifies an SP1 6.10 compressed proof directly, with the libraries and stage contracts beside it. `src/sp1/generated/` holds the contracts generated from SP1's own code: the Poseidon2 hash, and the compress machine's shape and constraints. |
| [`sp1-vectors/`](sp1-vectors/) | It holds the Rust tool that generates `src/sp1/generated/` and the SP1 verifier's fixtures from SP1's own code, and checks them. Its README lists where the verifier departs from SP1's code. |
| `script/` | It holds the Forge script of the SP1 verifier's development scenario. |
| `src/pq/` | [`PqKeyStore`](src/pq/PqKeyStore.sol) stores expanded ML-DSA-65 public keys. `src/pq/zknox/` holds `ZKNOX_dilithium65`, ZKNox's ML-DSA-65 verifier from the `mldsa-65` branch of ZKNoxHQ/ETHDILITHIUM at [`4c370bb`](https://github.com/ZKNoxHQ/ETHDILITHIUM/commit/4c370bb). `src/pq/f1600/` holds the Keccak-f[1600] helper that the verifier binds by code hash. Both are vendored unchanged, with their licences. **The vendored verifier is unaudited, so the vault also requires the ECDSA signature.** |
| `sstore2/`, `InterfaceVerifier/` | They hold the vendored verifier's two dependencies, which sit at the project root so that no remapping is needed. |
| `test/` | It holds a test file for each contract or area, with unit, fuzz and invariant tests. |
| `test/helpers/` | It holds shared test bases, a builder for state trees and a helper that signs checkpoints. |
| `test/mocks/` | It holds stand-ins such as tokens, a contract wallet, an inbox, an `ArbSys`, a vault whose roots for claims anyone sets, and a minter without `emissionsStart()`. |
| `test/fixtures/` | It holds withdrawal and hybrid signature vectors shared with the engine, ML-DSA-65 vectors, recorded mainnet and Sepolia data for the seed relay, and the SP1 verifier's test vectors and fixture proof in `sp1/`. The tests may read only this directory, `src/pq/f1600/` and the engine's `crates/core/tests/fixtures/`. The engine's fixtures hold the values on which the engine and the contracts must agree, such as the total MONKEY that the emission schedule has released by each time. |
| `test/pq/` | It holds the vendored verifier's gas probe, and the scripts that measured it on Anvil and Arbitrum. |
| [`foundry.toml`](foundry.toml) | It holds the compiler and build settings, and its comments give the reason for each. Foundry compiles the vendored verifier through the intermediate representation (IR) pipeline at 1,000,000 optimiser runs, under which the verifier fits the contract size limit of 24,576 bytes. |
| `snapshots/` | It holds the gas of the hybrid-signature paths, each measured from a cold start. It also holds the gas of the SP1 verifier's transactions and of each step of a price vote. CI compares the tests' gas with these figures. |

## Testing

You need Foundry 1.8.3. Run these commands from `contracts/`:

```shell
forge soldeer install
forge fmt --check
forge build
forge test
```

| Command | What it does |
| --- | --- |
| `forge soldeer install` | It installs the dependencies pinned in `soldeer.lock` into the ignored `dependencies/` directory. They are forge-std 1.17.0 and OpenZeppelin Contracts 5.7.0. It needs to run only once. |
| `forge fmt --check` | It prints nothing, and exits with status 0, when every file is formatted. |
| `forge build` | It compiles the contracts into the ignored `out/` directory. |
| `forge test` | It runs the unit, fuzz and invariant tests in about five minutes of CPU time. It ends with a line of the form `Ran <n> test suites in <time>: <n> tests passed, 0 failed, 0 skipped`. |

## Governance

A timelock with a nonzero delay governs the vault and `OperatorRegistry`. The deployment's multisig
proposes the timelock's changes. The timelock installs the signing key pair, approves releases, and
pauses deposits or withdrawals. A release is a build and configuration of the trading server's
enclave. The timelock also switches operator rotation on and off, installs an operator while
rotation is off, and moves the registry's parameters within limits set at deployment.

The guardian is the same multisig acting without the delay. It can only pause withdrawals for seven
days and retire the signing key. After a retirement, the vault rejects checkpoints and withdrawals
until the timelock installs a new key.

While rotation is on, anyone can close an election period once it has ended, and that call adopts
the next rotation set. A member's weight in the set sets its chance of being drawn for a turn. A
member that still qualifies but has no standby key ready, as while it moves to a new release, can be
kept from the previous set for a limited time. A close that misses its quorum keeps the previous
set's members that still qualify. Each kept member's weight is no more than its votes at the close.

[The vault's governance](../docs/security-model.md#the-vaults-governance),
[Elections and daily turns](../docs/security-model.md#elections-and-daily-turns) and
[How the operator is chosen](../ops/runbooks/operator-candidate.md#how-the-operator-is-chosen) give
the full rules, including eligibility and the quorum.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

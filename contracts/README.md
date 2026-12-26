<!-- prose-check -->
# Contracts

This Foundry project holds the Solidity contracts that keep the collateral, mint MONKEY, pay stakers
and choose the operator.

The trading server runs inside an enclave, which is a virtual machine whose memory the host machine
can neither read nor change. The operator runs the enclave's host, and holds the admin key that
signs the operator's administrative instructions to the trading server. The engine is the server's
state machine, and it keeps the trading balances and the withdrawal queue. The vault on Arbitrum One
holds every account's collateral as USDC, and it is not upgradeable.

At regular intervals, the enclave posts a checkpoint to the vault's checkpoint store. A checkpoint
commits to the state root, which is a fingerprint of the engine's whole state. A payment proven
against a checkpoint carries a Merkle proof that the state root holds the withdrawal approval, or
the cumulative entitlement, on which the payment is made. The store accepts only a checkpoint that
[extends the latest one](../docs/security-model.md#checks-against-the-vault).

The vault records the signing key pair that it accepts. The pair is an ECDSA key and an ML-DSA-65
key, and ML-DSA-65 is a post-quantum signature scheme. The enclave signs each checkpoint and
withdrawal with both keys, which this project calls a hybrid signature. The store accepts a
checkpoint only when both signatures come from that pair, and the vault applies the same check to a
withdrawal.

A watcher is anyone who replays the public log of every instruction that the trading server
processes, and checks each checkpoint against it. During a checkpoint's
[challenge window](../docs/security-model.md#the-challenge-window-and-the-cap), nothing proven
against it is paid, so a watcher has time to have a false checkpoint stopped. The window is 60
minutes at launch.

A distribution is the USDC that stakers earn. Withdrawals and distribution claims against
checkpoints younger than a day share a cap of a tenth of the vault's USDC per rolling 24 hours at
launch. Each payment counts against the cap for 24 to 25 hours, and a payment past the cap waits
until its checkpoint is a day old.

The exit lets every account recover its funds if checkpoints stop. The exit period is 14 days at
launch. Anyone can start the exit once the exit period has passed since the posting of the latest
checkpoint whose challenge window has ended. The exit pays each account what that checkpoint shows
that the vault owes it, as [The exit](../docs/security-model.md#the-exit) describes.

Test deployments of the contracts exist on Arbitrum Sepolia. `SeedRelay`, which carries the random
seed for the operators' daily turns from Ethereum, has a test deployment on Ethereum Sepolia. No
contract is deployed on a mainnet or holds real funds yet.

## Usage

A wallet, a staker or a watcher uses these entry points:

| Contract | Call | What it does |
| --- | --- | --- |
| `Vault` | `deposit`, `depositFor` | Takes a deposit of 10 to 1,000,000,000 USDC for the caller's account, or for a named one. |
| `Vault` | `withdraw`, `claimDistribution` | Pays a withdrawal that the enclave signed, or an account's distribution, proven against a checkpoint. |
| `Vault` | `latestSeq`, `latestRoot` | Reads the latest checkpoint that the store has accepted. |
| `Vault` | `startExit`, `registerExit`, `claimExit` | Starts the exit, registers an account's claim, and pays the claim once the period for registering claims has closed. |
| `Vault` | `refundDeposit` | Once the exit has started, refunds a deposit that the exit's checkpoint does not hold, as [The exit](../docs/security-model.md#the-exit) lists. |
| `ExitVerifier` | `previewClaim` | Calculates the amount that an account could register as its exit claim, without registering anything. |
| `MonkeyMinter` | `claimEmissions` | Mints the part of an account's proven MONKEY entitlement that the minter has not yet minted to that account. |
| `Staking` | `stake`, `delegate`, `startUnstake`, `completeUnstake` | Stakes MONKEY, delegates the stake's votes to operator candidates, and unstakes it after the cooldown. |

For example, a watcher reads the latest checkpoint that a vault holds with `cast`, which comes with
Foundry:

```shell
cast call <vault> 'latestSeq()(uint64)' --rpc-url <rpc-url>
cast call <vault> 'latestRoot()(bytes32)' --rpc-url <rpc-url>
```

`<vault>` is a deployed vault's address, such as the test vault in
[`config/release/staging.toml`](../config/release/staging.toml). `<rpc-url>` is an RPC endpoint for
its chain. The first call prints the sequence number of the last instruction that the checkpoint
covers, and the second prints its state root as 32 bytes of hex.
[The vault's checkpoints](../docs/verifying.md#the-vaults-checkpoints) describes the checks.

These pages describe how to deploy and run the contracts:

| Page | What it covers |
| --- | --- |
| [Deploy the contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) | It gives the order in which the timelock, the ML-DSA-65 verifier and the vault are deployed, and the checks that the vault's constructor makes. |
| [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key) | It describes how to deploy a signing key's expanded ML-DSA-65 public key, and check it, before the timelock installs the pair. |
| [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts) | It gives the order of `LogHeads`, the seed contracts, `OperatorSchedule`, `ParameterVote` and `FaultProof`. |
| [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) | It gives the order in which `SeedReceiver`, `SeedRelay` and the schedule are deployed. |
| [`production-deployment.toml`](../ops/runbooks/production-deployment.toml) | It holds the launch values of the constructors, and of the operator's initialisation of emissions and staking. |
| [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) | It covers registering as a candidate, elections and daily turns. |
| [`scripts/`](../scripts/) | Its development scenarios that run on Anvil deploy these contracts to a local chain, and drive them with the trading server. |

## Layout

| Part | Contents |
| --- | --- |
| [`src/`](src/) | It holds the contracts, in the areas below. Each contract's NatSpec comments document its rules, its events and the reasons it reverts. |
| `src/`, custody | [`Vault`](src/Vault.sol) holds the collateral, and [`CheckpointStore`](src/CheckpointStore.sol) records its checkpoints. [`ExitVerifier`](src/ExitVerifier.sol) and its [`StateTree`](src/StateTree.sol) library check the proofs that the vault pays on, and value the exit's claims. |
| `src/`, signatures | [`PqVerifier`](src/PqVerifier.sol) checks the ML-DSA-65 half of a hybrid signature, through the vendored verifier in `src/pq/`. |
| `src/`, MONKEY | [`MonkeyMinter`](src/MonkeyMinter.sol) is the token's only minter, and [`MonkeyToken`](src/MonkeyToken.sol) is the capped token. |
| `src/`, staking and disputes | [`Staking`](src/Staking.sol) holds staked MONKEY. [`BondEscrow`](src/BondEscrow.sol) holds the bonds that challenges of checkpoints post. [`FaultProof`](src/FaultProof.sol) proves that an enclave signed two different histories of the log. |
| `src/`, operator choice | [`OperatorRegistry`](src/OperatorRegistry.sol) registers operator candidates and names the operator. [`RegistrationCheck`](src/RegistrationCheck.sol) checks a registration's signatures. [`TurnHolding`](src/TurnHolding.sol) tells the registry whether a candidate holds a turn or may hold its keys, so that such a member cannot deregister. [Elections and daily turns](../docs/security-model.md#elections-and-daily-turns), [How the operator is chosen](../ops/runbooks/operator-candidate.md#how-the-operator-is-chosen) and [Daily turns](../ops/runbooks/operator-candidate.md#daily-turns) give the rules for eligibility, the quorum and the rotation sets. [`RegistryLens`](src/RegistryLens.sol) gives a paged view of the registry. [`InputRecords`](src/InputRecords.sol), which `Staking` and the registry inherit, keeps the count, a running hash and the block time of the events that the trading server copies from those two contracts. |
| `src/`, daily turns | [`LogHeads`](src/LogHeads.sol) records each log head that the enclave signs, so that the host cannot roll back or fork the log unnoticed. A log head is the sequence number of the newest instruction, with a running digest of every instruction up to it. [`OperatorSchedule`](src/OperatorSchedule.sol) draws each turn's member from the rotation set. When the operator stops posting log heads, the schedule's liveness rule can promote a member's standby key to the vault's signing key. A standby key is a key that a member's enclave keeps ready, and [`StandbyCheck`](src/StandbyCheck.sol) checks it. [`ParameterVote`](src/ParameterVote.sol) holds the members' votes on changes to the trading parameters. [`GovernanceRecord`](src/GovernanceRecord.sol) records the `ParameterVote` contract and the `FaultProof` contract. |
| `src/`, seeds | [`SeedSchedule`](src/SeedSchedule.sol), [`SeedRelay`](src/SeedRelay.sol) on Ethereum and [`SeedReceiver`](src/SeedReceiver.sol) give each turn's draw its random seed. |
| `src/`, sub-accounts | [`SubAccountFactory`](src/SubAccountFactory.sol) deploys a trader's sub-account, a [`SubAccount`](src/SubAccount.sol) clone that pays only its owner. |
| `src/`, Arbitrum | [`ArbSys`](src/ArbSys.sol) is the interface to Arbitrum's system contract. |
| `src/pq/` | [`PqKeyStore`](src/pq/PqKeyStore.sol) stores the expanded form of an ML-DSA-65 public key. `src/pq/zknox/` holds the vendored verifier, `ZKNOX_dilithium65`, which is ZKNox's ML-DSA-65 verifier from the `mldsa-65` branch of ZKNoxHQ/ETHDILITHIUM at [`4c370bb`](https://github.com/ZKNoxHQ/ETHDILITHIUM/commit/4c370bb). `src/pq/f1600/` holds the Keccak-f[1600] helper that the verifier binds by code hash. The verifier and the helper are vendored unchanged with their licences. **The vendored verifier is unaudited, so the vault also requires the ECDSA signature.** |
| `sstore2/`, `InterfaceVerifier/` | They hold the vendored verifier's two dependencies, at the project root, where its imports find them without a remapping. A remapping would change every contract's code. |
| `test/` | It holds a test file for each contract or area, with unit, fuzz and invariant tests. |
| `test/helpers/` | It holds shared test bases, a builder for state trees and a helper that signs checkpoints. |
| `test/mocks/` | It holds the stand-ins that the tests and scenarios use, such as tokens, a contract wallet, an inbox and an `ArbSys`. A claim root is a state root that a claim proves against. The directory also holds a vault whose claim roots anyone sets, and an older minter that the trading server rejects. |
| `test/fixtures/` | It holds the withdrawal and hybrid signature vectors shared with the engine, the ML-DSA-65 vectors for the vendored verifier, and recorded mainnet and Sepolia data for the seed relay. The tests may read only this directory, the helper's code in `src/pq/f1600/`, and the engine's `crates/core/tests/fixtures/`. The engine's fixtures hold the values on which the engine and the contracts must agree. They are the proofs of withdrawals, entitlements and the exit, and the total MONKEY that the emission schedule has released by each point in time. |
| `test/pq/` | It holds the vendored verifier's gas probe, and the scripts that measured it on Anvil and Arbitrum. |
| [`foundry.toml`](foundry.toml) | It pins solc 0.8.36 and the `cancun` EVM version, which the vault's transient-storage reentrancy guard needs. It turns on the optimiser, without which the vault exceeds the contract size limit of 24,576 bytes. Foundry compiles the vendored verifier and `PqKeyStore` separately, through the intermediate representation (IR) pipeline at 1,000,000 optimiser runs. The verifier fits the size limit under those settings, and no other contract imports the two. |
| `snapshots/` | It holds the gas of an ML-DSA check, and of a checkpoint and a withdrawal with hybrid signatures, each measured from a cold start. CI compares the tests' gas with these figures. |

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
until the timelock installs a new key. The security model's
[governance section](../docs/security-model.md#the-vaults-governance) gives the full rules.

While operator rotation is on, the members of a rotation set take daily turns as the operator. Each
close of an election period adopts a new set. A member's weight in the set is its votes at the
close, and it sets the member's chance of being drawn for a turn. A member kept from the previous
set, because the close missed its quorum or the member was between standby keys, has a weight of no
more than those votes. The operator-choice row of the layout links the full rules.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

<!-- prose-check -->
# Contracts

This Foundry project holds the Solidity contracts that keep the collateral, mint MONKEY, pay stakers
and choose the operator.

The trading server runs inside an enclave, which is a virtual machine whose memory the host machine
can neither read nor change. The engine is the server's state machine, and it keeps the trading
balances and the withdrawal queue. The vault on Arbitrum One holds every account's collateral as
USDC. It accepts deposits and pays withdrawals, and it is not upgradeable.

At regular intervals, the enclave posts a checkpoint to the vault's checkpoint store. A checkpoint
commits to the state root, which is a fingerprint of the engine's whole state. The store accepts
only a checkpoint that [extends the latest one](../docs/security-model.md#checks-against-the-vault).

The enclave's signing key pair is an ECDSA key and an ML-DSA-65 key, and the enclave signs each
checkpoint and withdrawal with both. The store accepts a checkpoint only when both signatures are
the vault's signing key pair's. The vault checks a withdrawal's two signatures the same way.

The vault pays a withdrawal that the enclave approves, once the approval is proven against a
checkpoint that the store has accepted. A watcher is anyone who replays the public log of every
instruction that the trading server processes, and checks each checkpoint against it. During a
checkpoint's [challenge window](../docs/security-model.md#the-challenge-window-and-the-cap), nothing
proven against it is paid, so a watcher has time to have a false checkpoint stopped.

A distribution is the USDC that stakers earn. Withdrawals and distribution claims against
checkpoints younger than a day share a cap. At launch, the cap is a tenth of the vault's USDC per
rolling 24 hours, and each payment counts against it for 24 to 25 hours.

The exit lets every account recover its funds if checkpoints stop. The exit period is 14 days at
launch. Anyone can start the exit once the exit period has passed since the posting of the latest
checkpoint whose challenge window has ended. The exit pays each account what that checkpoint shows
that the vault owes it, as [The exit](../docs/security-model.md#the-exit) describes.

Test deployments of the contracts exist on Arbitrum Sepolia. No contract is deployed on a mainnet or
holds real funds yet.

## Usage

A wallet, a staker or a watcher uses these entry points:

| Contract | Call | What it does |
| --- | --- | --- |
| `Vault` | `deposit`, `depositFor` | Takes a deposit of 10 to 1,000,000,000 USDC for the caller's account, or for a named one. |
| `Vault` | `withdraw`, `claimDistribution` | Pays a withdrawal that the enclave signed, or an account's distribution, proven against a checkpoint. |
| `Vault` | `startExit`, `registerExit`, `claimExit` | Starts the exit, registers an account's claim, and pays the claim once the period for registering claims has closed. |
| `Vault` | `refundDeposit` | Once the exit has started, refunds a deposit that the exit's checkpoint does not hold, as [The exit](../docs/security-model.md#the-exit) lists. |
| `ExitVerifier` | `previewClaim` | Calculates the claim that an account's equity and matching deposit credits would register in the exit, without registering it. |
| `MonkeyMinter` | `claimEmissions` | Mints an account's MONKEY entitlement, proven against a checkpoint. |
| `Staking` | `stake`, `delegate`, `startUnstake`, `completeUnstake` | Stakes MONKEY, delegates the stake's votes to operator candidates, and unstakes it after the cooldown. |

For example, anyone can read the latest checkpoint that the vault holds:

```shell
cast call <vault> 'latestSeq()(uint64)' --rpc-url <rpc-url>
cast call <vault> 'latestRoot()(bytes32)' --rpc-url <rpc-url>
```

`<vault>` is the vault's address, and `<rpc-url>` is an Arbitrum RPC endpoint. The first call prints
the sequence number of the last instruction that the checkpoint covers. The second prints its state
root as 32 bytes of hex. [The vault's checkpoints](../docs/verifying.md#the-vaults-checkpoints)
describes how to check checkpoints against a replay of the log.

These pages describe how to deploy and run the contracts:

| Page | What it covers |
| --- | --- |
| [Deploy the contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) | The order in which the timelock, the ML-DSA-65 verifier and the vault are deployed, and the checks that the vault's constructor makes |
| [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key) | How to deploy and check a signing key's ML-DSA-65 blob before the timelock installs the pair |
| [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts) | The order of `LogHeads`, the seed contracts, `OperatorSchedule`, `ParameterVote` and `FaultProof` |
| [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) | The order in which `SeedReceiver`, `SeedRelay` and the schedule are deployed |
| [`production-deployment.toml`](../ops/runbooks/production-deployment.toml) | The launch values of the constructors and of the operator's two initialisations |
| [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) | Registering as a candidate, elections and daily turns |

The development scenarios in [`scripts/`](../scripts/) that run on Anvil deploy these contracts to a
local chain, and drive them with the trading server.

## Layout

| Part | Contents |
| --- | --- |
| [`src/`](src/) | The contracts, in the areas below. Each contract's NatSpec comments document its rules, its events and the reasons it reverts. |
| `src/`, custody | [`Vault`](src/Vault.sol) and its [`CheckpointStore`](src/CheckpointStore.sol). [`ExitVerifier`](src/ExitVerifier.sol) and its [`StateTree`](src/StateTree.sol) library check the proofs that the vault pays on, and value the exit's claims. |
| `src/`, signatures | [`PqVerifier`](src/PqVerifier.sol), which checks the ML-DSA-65 half of the enclave's signatures. |
| `src/`, MONKEY | [`MonkeyMinter`](src/MonkeyMinter.sol), the token's only minter, and [`MonkeyToken`](src/MonkeyToken.sol), the capped token. |
| `src/`, staking and disputes | [`Staking`](src/Staking.sol). [`BondEscrow`](src/BondEscrow.sol) holds the bonds that challenges of checkpoints post. [`FaultProof`](src/FaultProof.sol) proves that an enclave signed two histories. |
| `src/`, operator choice | [`OperatorRegistry`](src/OperatorRegistry.sol) registers candidates and names the operator. [`RegistrationCheck`](src/RegistrationCheck.sol) checks a registration's signatures, [`TurnHolding`](src/TurnHolding.sol) finds who holds a turn, and [`RegistryLens`](src/RegistryLens.sol) gives a paged view of the registry. [`InputRecords`](src/InputRecords.sol) counts the events that the engine mirrors. |
| `src/`, daily turns | [`OperatorSchedule`](src/OperatorSchedule.sol) draws each daily turn and runs the liveness rule. [`StandbyCheck`](src/StandbyCheck.sol) checks a standby key. [`LogHeads`](src/LogHeads.sol) records the enclave's signed log heads. [`ParameterVote`](src/ParameterVote.sol) holds the members' votes, and [`GovernanceRecord`](src/GovernanceRecord.sol) names that vote and the fault proof. |
| `src/`, seeds | [`SeedSchedule`](src/SeedSchedule.sol), [`SeedRelay`](src/SeedRelay.sol) on Ethereum, and [`SeedReceiver`](src/SeedReceiver.sol), which give each daily turn its random seed. |
| `src/`, sub-accounts | [`SubAccountFactory`](src/SubAccountFactory.sol), and the [`SubAccount`](src/SubAccount.sol) clone, which pays only its owner. |
| `src/`, Arbitrum | [`ArbSys`](src/ArbSys.sol), the interface to Arbitrum's system contract. |
| `src/pq/` | [`PqKeyStore`](src/pq/PqKeyStore.sol), which stores expanded ML-DSA-65 keys. Beside it, `ZKNOX_dilithium65`, ZKNox's ML-DSA-65 verifier from ZKNoxHQ/ETHDILITHIUM's `mldsa-65` at [`4c370bb`](https://github.com/ZKNoxHQ/ETHDILITHIUM/commit/4c370bb), and the Keccak-f[1600] helper that it binds by code hash. Both are vendored unchanged with their licences. **The verifier is unaudited, so the vault also requires the ECDSA signature.** |
| `sstore2/`, `InterfaceVerifier/` | The verifier's two vendored dependencies. They sit at the project root, where the verifier's imports find them without a remapping. A remapping would change every contract's code. |
| `test/` | A test file for each contract or area, with unit, fuzz and invariant tests. |
| `test/helpers/` | Shared test bases, a builder for state trees and a signer of checkpoints. |
| `test/mocks/` | Stand-ins for the tests and scenarios: tokens, a contract wallet, an inbox, an `ArbSys`, a vault whose claim roots anyone sets, and a minter with no emission start. |
| `test/fixtures/` | The withdrawal and hybrid signature vectors shared with the engine, the ML-DSA-65 vectors for the verifier, and recorded mainnet and Sepolia data for the seed relay. |
| `test/pq/` | The verifier's gas probe, and the scripts that measured it on Anvil and Arbitrum. |
| `snapshots/` | The gas of an ML-DSA check, and of a hybrid checkpoint and withdrawal, each measured from a cold start. CI compares the tests' gas with these figures. |

## Testing

You need Foundry 1.8.3. Run the following from `contracts/`:

```shell
forge soldeer install
forge fmt --check
forge build
forge test
```

`forge soldeer install` installs the dependencies pinned in `soldeer.lock` into the ignored
`dependencies/` directory. It needs to run only once. The dependencies are forge-std 1.17.0 and
OpenZeppelin Contracts 5.7.0. `forge test` runs the unit, fuzz and invariant tests in about five
minutes of CPU time. It ends with a line of the form
`Ran <n> test suites in <time>: <n> tests passed, 0 failed, 0 skipped`.

[`foundry.toml`](foundry.toml) pins solc 0.8.36 and the `cancun` EVM version, which the vault's
transient-storage reentrancy guard needs. It turns on the optimiser, without which the vault exceeds
the contract size limit of 24,576 bytes. Foundry compiles the ML-DSA-65 verifier and `PqKeyStore`
separately, through the intermediate representation (IR) pipeline at 1,000,000 optimiser runs. The
verifier fits the size limit under those settings. No other contract imports the two.

The tests may read only `test/fixtures/`, the helper's code in `src/pq/f1600/`, and the engine's
`crates/core/tests/fixtures/`. The engine's fixtures hold what the engine and the contracts must
agree on: the proofs of withdrawals, entitlements and the exit, and the total emissions released by
each time.

## Governance

A timelock with a nonzero delay governs the vault and `OperatorRegistry`. The deployment's multisig
proposes the timelock's changes. The timelock installs the signing key pair, approves releases, and
pauses deposits or withdrawals. A release is a build and configuration of the trading server's
enclave. The timelock also switches operator rotation on and off, installs an operator while
rotation is off, and moves the registry's parameters within limits set at deployment.

The guardian is the same multisig acting without the delay. It can only pause withdrawals for seven
days and retire the signing key. After a retirement, the vault rejects checkpoints and withdrawals
until the timelock installs a new key.
[The vault's governance](../docs/security-model.md#the-vaults-governance) gives the full rules.

Under operator rotation, the members of a rotation set take daily turns as the operator. Each close
of an election period adopts a new set, in which a member carried over has a weight of no more than
its votes at the close. [Elections and daily turns](../docs/security-model.md#elections-and-daily-turns)
and [How the operator is chosen](../ops/runbooks/operator-candidate.md#how-the-operator-is-chosen)
give the rules for the sets and the draws.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

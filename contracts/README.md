<!-- prose-check -->
# Contracts

This Foundry project holds the Solidity contracts that keep the collateral, mint MONKEY, pay stakers
and choose the operator.

The trading server runs inside an enclave, which is a virtual machine whose memory the host machine
can neither read nor change. The engine keeps the trading balances and the withdrawal queue. The
vault on Arbitrum One holds every account's collateral as USDC, accepts deposits and pays
withdrawals.

At regular intervals, the enclave posts a checkpoint to the vault's checkpoint store. A checkpoint
commits to the state root, which is a fingerprint of the engine's whole state. The enclave's signing
key pair is an ECDSA key and an ML-DSA-65 key, and it signs each checkpoint and withdrawal with
both. The store accepts a checkpoint, and the vault a withdrawal, only when both signatures are
those of the vault's signing key pair. A signer epoch is the period in which one pair is installed.

The store accepts a checkpoint only when all of these conditions hold:

- the checkpoint extends the latest checkpoint;
- it was signed under the vault's current signer epoch;
- its timestamp is within a set tolerance of the block's time.

The vault pays a withdrawal that the enclave approves once the approval is proven against a
checkpoint that the store has accepted. A watcher is anyone who replays the published log and checks
each checkpoint against it. To give a watcher time to have a false checkpoint stopped, nothing
proven against a checkpoint is paid until its challenge window has passed.

Withdrawals and distribution claims against checkpoints younger than a day also share a cap. At
launch, the cap is a tenth of the vault's USDC per rolling 24 hours. Each payment counts against the
cap for 24 to 25 hours.

Anyone can start the vault's exit once the exit period has passed since the latest checkpoint past
its window was posted. The exit period is 14 days at launch. The exit pays each account what that
checkpoint shows that the vault owes it. The vault is not upgradeable. Test deployments of the
contracts exist on Arbitrum Sepolia. No contract is deployed on a mainnet or holds real funds yet.

## Usage

A wallet, a staker or a watcher uses these entry points:

| Contract | Call | What it does |
| --- | --- | --- |
| `Vault` | `deposit`, `depositFor` | Takes a deposit of 10 to 1,000,000,000 USDC for the caller's account, or for a named one. |
| `Vault` | `withdraw`, `claimDistribution` | Pays a withdrawal that the enclave signed, or an account's USDC distribution, against a checkpoint. |
| `Vault` | `startExit`, `registerExit`, `claimExit`, `refundDeposit` | Starts the exit, registers an account's claim, pays it, and refunds a deposit. |
| `ExitVerifier` | `previewClaim` | Values what an account's proof would register in the exit, without registering anything. |
| `MonkeyMinter` | `claimEmissions` | Mints an account's MONKEY entitlement, proven against a checkpoint. |
| `Staking` | `stake`, `delegate`, `startUnstake`, `completeUnstake` | Stakes MONKEY, delegates its votes to operator candidates, and unstakes after the cooldown. |

For example, a watcher reads the latest checkpoint's sequence number and state root from the vault:

```shell
cast call $VAULT 'latestSeq()(uint64)' --rpc-url $RPC
cast call $VAULT 'latestRoot()(bytes32)' --rpc-url $RPC
```

[Verifying the trading server](../docs/verifying.md) compares them with a replay of the log. Each
contract's NatSpec comments document its calls, its rules, its events and the reasons it reverts.

These runbooks describe how to deploy the contracts:

- [Deploy the contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) gives the
  order of the timelock, the ML-DSA-65 verifier and the vault, and the constructor's checks.
- [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key)
  describes how to deploy and check a signing key's ML-DSA-65 blob before the timelock installs it.
- [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts)
  and [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) give the order of
  the log heads, the seed contracts, the schedule, the vote and the fault proof.

[`production-deployment.toml`](../ops/runbooks/production-deployment.toml) holds every launch value
that a constructor takes. The development scenarios in [`scripts/`](../scripts/) that run on Anvil
deploy these contracts to a local chain, and drive them with the trading server.

## Layout

| Part | Contents |
| --- | --- |
| `src/`, custody | `Vault`, its `CheckpointStore`, and `ExitVerifier` with its `StateTree` library, which check the vault's proofs |
| `src/`, signatures | `PqVerifier`, which checks the ML-DSA-65 half of a signature, and `PqKeyStore`, which stores expanded keys |
| `src/`, MONKEY | `MonkeyMinter`, the token's only minter, and `MonkeyToken`, the capped token |
| `src/`, staking and disputes | `Staking`, `BondEscrow`, which holds challenges' bonds, and `FaultProof`, which proves that an enclave signed two histories |
| `src/`, operator choice | `OperatorRegistry`, with `RegistrationCheck`, `TurnHolding`, `RegistryLens` and `InputRecords` |
| `src/`, daily turns | `OperatorSchedule`, `StandbyCheck`, `LogHeads`, `ParameterVote` and `GovernanceRecord` |
| `src/`, seeds | `SeedSchedule`, `SeedRelay` on Ethereum, and `SeedReceiver` |
| `src/`, sub-accounts | `SubAccountFactory`, and the `SubAccount` clone, which pays only its owner |
| `src/`, Arbitrum | `ArbSys`, the interface to Arbitrum's system contract |
| `src/pq/` | `ZKNOX_dilithium65`, ZKNox's ML-DSA-65 verifier from ZKNoxHQ/ETHDILITHIUM's `mldsa-65` at `4c370bb`, and the Keccak-f[1600] helper that it binds by code hash. Both are vendored unchanged from their upstream commits with their licences. **The verifier is unaudited, so the vault also requires the ECDSA signature.** |
| `sstore2/`, `InterfaceVerifier/` | The verifier's two vendored dependencies, which sit where its imports find them, since a remapping would change every contract's code |
| `test/` | A test file for each contract or area, with unit, fuzz and invariant tests |
| `test/helpers/` | Shared test bases, a builder for state trees and a signer of checkpoints |
| `test/mocks/` | Stand-ins for the tests and scenarios, such as tokens, a contract wallet and an `ArbSys` |
| `test/fixtures/` | Vectors shared with the engine, ML-DSA-65 vectors for the verifier, and recorded seed relay data |
| `test/pq/` | The verifier's gas probe, and the scripts that measured it on Anvil and Arbitrum |
| `snapshots/` | The gas of an ML-DSA check, and of a hybrid checkpoint and withdrawal, which CI compares the tests' gas with |

## Testing

You need Foundry 1.8.3. Run the following from `contracts/`:

```shell
forge soldeer install
forge fmt --check
forge build
forge test
```

`forge soldeer install` installs the dependencies pinned in `soldeer.lock`, once, into the ignored
`dependencies/` directory. They are forge-std 1.17.0 and OpenZeppelin Contracts 5.7.0. `forge test`
runs the unit, fuzz and invariant tests in about five minutes of CPU time. It ends with a line of
the form `Ran <n> test suites in <time>: <n> tests passed, 0 failed, 0 skipped`.

[`foundry.toml`](foundry.toml) pins solc 0.8.36 and the `cancun` EVM version, which the vault's
transient-storage reentrancy guard needs. It turns on the optimiser, without which the vault exceeds
the contract size limit of 24,576 bytes. The verifier and the key store compile apart through the
intermediate representation (IR) pipeline at 1,000,000 optimiser runs, under which the verifier fits
that limit. No other contract imports the verifier or the key store.

The tests may read only `test/fixtures/`, the helper's code in `src/pq/f1600/`, and the engine's
`crates/core/tests/fixtures/`. The engine's fixtures hold the proofs of withdrawals, entitlements
and the exit, and the emissions released at each time. The engine and the contracts must agree on
them.

## Governance

A timelock with a nonzero delay governs the vault and the registry, and the deployment's multisig
proposes its changes. The timelock installs the signing key pair, approves releases, and pauses
deposits or withdrawals. It switches operator rotation on and off, and installs an operator while
rotation is off. It also moves the registry's parameters within limits set at deployment.

The guardian is the same multisig acting without the delay. It can only pause withdrawals for seven
days, and retire the signing key until the timelock installs another.
[The vault's governance](../docs/security-model.md#the-vaults-governance) gives the full rules,
including the releases that may hold the enclave's keys.

While rotation is on, each close of an election period adopts a rotation set, which takes effect
seven days and a finality margin later. A member that a close carries into the new set is weighted
by no more than its votes at that close.
[How the operator is chosen](../ops/runbooks/operator-candidate.md#how-the-operator-is-chosen) and
[Daily turns](../ops/runbooks/operator-candidate.md#daily-turns) give the rules for the sets.

The schedule draws each daily turn from the set in effect, with a seed relayed from Ethereum. When
none was relayed, the draw takes two calls a block apart. The first records the block whose hash the
fallback seed folds in, and the second draws. [The seed relay](../docs/security-model.md#the-seed-relay)
states what Arbitrum's sequencer can do to such a draw.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

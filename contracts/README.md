<!-- prose-check -->
# Contracts

The Solidity contracts that hold the collateral, mint MONKEY, pay stakers and choose the operator,
as a Foundry project.

The vault on Arbitrum One holds every account's collateral as USDC. The engine keeps the trading
balances and the withdrawal queue. The vault accepts deposits. It pays each withdrawal that the
enclave approves, once the approval is proven against a checkpoint that the vault's checkpoint store
has accepted.

The enclave signs each checkpoint and withdrawal with both of its keys, ECDSA and ML-DSA-65. The
vault accepts each only when both signatures are its signer's. The store accepts a checkpoint only
when it extends the last one, under the vault's current signer epoch. Its timestamp must also be
within a set tolerance of the block's time.

A watcher is anyone who replays the published log and checks each checkpoint against it. To give a
watcher time to have a false checkpoint stopped, nothing proven against a checkpoint is paid until
its challenge window has passed. Withdrawals and distribution claims against checkpoints younger
than a day also share a cap of a tenth of the vault's USDC per rolling 24 hours. Each payment counts
against the cap for 24 to 25 hours.

If no checkpoint passes its window for the exit period, anyone can start the vault's exit. The exit
pays each account what the latest checkpoint past its window shows that the vault owes it. The vault
is not upgradeable. None of the contracts has been deployed to a public network yet.

## Usage

The runbooks deploy the contracts and give the values they take:

- [Deploy and rollback](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) gives the
  order in which the timelock, the ML-DSA-65 verifier and the vault are deployed. It also gives the
  checks that the vault's constructor applies.
- [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key)
  deploys a signer's key blob, and checks it before the timelock installs the key pair.
- [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts)
  gives the order of the log heads, the seed contracts, the schedule, the parameter vote and the
  fault proof.
- [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) gives the order in which
  the seed receiver, the relay and the schedule are deployed.
- [`production-deployment.toml`](../ops/runbooks/production-deployment.toml) holds the launch
  values, such as the timelock's delay, the emission budget, the exit period and the claim window.
  It also holds the staleness limit, the staking epoch and cooldown, the schedule's heartbeat rule,
  take window, switch budget and bounds, and the parameter vote's windows.
- [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) covers registering with
  the registry, elections and daily turns.

The development scenarios in `scripts/` that run on Anvil deploy these contracts to a local chain,
and drive them with the trading server.

A timelock with a nonzero delay governs the vault and the registry, with the deployment's multisig
as its proposer. The timelock does the following:

- rotates the signing key pair, and points the vault at its `PqVerifier`;
- approves releases, and pauses deposits or withdrawals;
- switches operator rotation on and off, and installs an operator while rotation is off;
- moves the registry's parameters within the bounds set at deployment.

While the registry's `rotationEnabled()` is false, only the timelock changes the vault's release. A
release belongs to the first candidate that the timelock approves it for or installs on it. The
deployment's release belongs to the deployment's operator. The registry rejects a release for any
other candidate. The guardian is the same multisig acting without the delay. It can only pause
withdrawals for seven days, and retire the signing key until the timelock installs another.

While rotation is on, each close of a staking epoch that reaches a quorum adopts a rotation set of
the eligible candidates, weighted by their votes. The set takes effect seven days and a finality
margin later. [Daily turns](../ops/runbooks/operator-candidate.md#daily-turns) gives the rules for
eligibility, the quorum, a member between standby keys and a close without a quorum. The schedule
draws each daily turn from the set in effect, with the seed relayed from Ethereum for that turn.

When no seed was relayed, the draw takes two calls a block apart. The first records the block whose
hash the fallback seed folds in, and the second draws.
[The security model](../docs/security-model.md#the-seed-relay) states what Arbitrum's sequencer can
do to such a draw.

## Layout

`src/` holds these contracts. Each one's NatSpec comments document its rules, its events and the
reasons it reverts.

| Contract | Where it runs | Purpose |
| --- | --- | --- |
| `Vault` | Arbitrum | Holds the USDC collateral, and takes deposits of 10 to 1,000,000,000 USDC. It pays withdrawals and USDC distribution claims proven against the checkpoints that its `CheckpointStore` records. It gives `MonkeyMinter` the roots that MONKEY claims prove against, and runs the exit if checkpoints stop. Each signer epoch's signer is a pair of the enclave's address and its ML-DSA-65 key's id, as is a promoted standby key. Every checkpoint and withdrawal carries both signatures. |
| `CheckpointStore` | Arbitrum, deployed by `Vault` | Records the checkpoints that the enclave signs for the vault, and keeps each one for good with its signer and the time it was posted. Beside the state root, a checkpoint commits to the log behind it. It holds the command prefix, the timestamp of the command at its seq, the signer epoch and turn assignment it was signed under, and the link of the command seal chain. The store accepts a checkpoint only if it names the latest checkpoint as its parent and extends it, and names the vault's current signer epoch. Its timestamp must be no earlier than its parent's, and within a tolerance of the block's time that is set at deployment, 15 minutes in production. The store rejects a withdrawal or claim proven against a checkpoint until the checkpoint's challenge window has passed, which takes 60 minutes in production. Withdrawals and distribution claims against checkpoints younger than a day share a cap, a tenth of the vault's USDC per rolling 24 hours in production. The store keeps the cap in hourly buckets, so each payment counts for 24 to 25 hours. A payment past the cap waits until its checkpoint is a day old. The store names the checkpoint that the exit runs against. The window, the cap's share and the day are fixed at deployment. The vault deploys the store at its second contract-creation nonce, where the trading server finds it. |
| `PqVerifier` | Arbitrum | Checks the ML-DSA-65 half of the enclave's signatures, over `engine.hybrid.v1` and the digest. It calls the pinned verifier under a fixed gas cap, which is the only cap on the check, and reads the key's blob from `PqKeyStore` by its id. If it fails, the timelock points the vault at another `PqVerifier`. |
| `PqKeyStore` | Arbitrum | Expands an ML-DSA-65 public key on chain into the blob that the verifier reads. It stores the blob as contract code under the key's id, which is the keccak-256 of the key. Anyone can store a key, and a blob is only ever its key's expansion. |
| `ZKNOX_dilithium65` | Arbitrum, vendored | ZKNox's ML-DSA-65 verifier, from ZKNoxHQ/ETHDILITHIUM's `mldsa-65` at `4c370bb`, with the Keccak-f[1600] helper that it binds by code hash. It is unaudited, so the vault requires its ECDSA check as well. |
| `ExitVerifier` | Arbitrum, created by `Vault` | The vault's proof checker for the exit. It values accounts at the exit's root and matches deposit receipts. The vault creates it from creation code that a separate contract holds, and pins that code's hash. Anyone can call `previewClaim` to see what an account's equity and credits register, without registering anything. A wallet can therefore check its proof before the exit and during it. |
| `StateTree` | A library of `ExitVerifier` | Checks a proof against the engine's state root, which is a sparse Merkle tree hashed with keccak-256. |
| `MonkeyMinter` | Arbitrum | MONKEY's only minter, for good. It deploys the token, and mints each account's proven emission entitlement less what it has already minted for the account. It counts one total for each account across every vault that it has followed. It never mints more in total than the engine's emission schedule has released by the block's time. The timelock names the vault whose roots mint, which must be under the same timelock. The timelock moves the minter to another vault only once the guardian has retired the current vault's signer. |
| `MonkeyToken` | Arbitrum | The capped MONKEY ERC-20 token, which only `MonkeyMinter` mints. |
| `SubAccountFactory` | Arbitrum | Deploys a trader's sub-account, for anyone, at the address that the engine derives from the trader's address and the sub-account's index. The vault may already have paid that address. Deploying it again changes nothing. |
| `SubAccount` | Arbitrum, cloned by `SubAccountFactory` | A minimal clone that pays its whole balance of a token to its owner, which is the trader, and nowhere else. Anyone can sweep it, and nothing changes its owner. |
| `Staking` | Arbitrum | Holds staked MONKEY. Stakers delegate votes to operator candidates. It enforces the unstaking cooldown, and locks candidates' self-bonds. It records each account's stake, pending unstake and self-bond by block. The dispute contracts of the vault that the registry follows can reserve and slash stake. For a proven fault, they slash a member's self-bond first. |
| `BondEscrow` | Arbitrum | Holds the USDC bonds that challenges of the vault's checkpoints post, and takes each bond only from a dispute contract that the vault names. It returns a bond, forfeits it, or forfeits an inconclusive challenge's share and returns the rest. The dispute contract that posted a bond pays the dispute's winners from what it forfeited, and pays nothing else. Each kind of dispute's bond is its base bond times a multiplier. A lost or inconclusive challenge sets the multiplier to twice the one its bond was posted at, unless it is already higher, up to a cap. That challenge also restarts the halving period, and the multiplier halves after each halving period with no such challenge. The escrow has no owner. |
| `OperatorRegistry` | Arbitrum | Registers operator candidates and chooses the rotation set at each close. It names the operator by election, by promotion or by daily turns, and qualifies a candidate by the self-bond that `Staking` locks now. Each admin key that it names is a pair of an address and an ML-DSA-65 key. A candidate registers a key only with both halves' authorization, which `RegistrationCheck` checks, ECDSA first and then ML-DSA-65 through the verifier that the vault names. The registry deploys `Staking`, `RegistrationCheck` and `TurnHolding`, which walks the turns for `holdsTurn`. The timelock names the vault and the schedule that the registry follows, together. It changes them only while rotation is off and no drawn turn runs. Except to name a first schedule, it also changes them only once the guardian has retired the signer of the vault that the registry follows. |
| `RegistryLens` | Arbitrum | A read-only, paged view of the registry, which the trading server reads for `/v1/operators`. |
| `InputRecords` | Arbitrum, inherited by `Staking` and `OperatorRegistry` | Keeps the count, the running keccak-256 hash and the block time of each event that the engine mirrors from them. `crates/core/tests/fixtures/input_records.json` holds vectors of their encoding. |
| `OperatorSchedule` | Arbitrum | Records the rotation sets, and draws daily turns from them by stake. It runs the liveness rule, skips, promotions and standby keys. A standby key is a pair of an address and an ML-DSA-65 key, which a promotion installs as the vault's signer. It deploys `StandbyCheck`. |
| `StandbyCheck` | Arbitrum, created by `OperatorSchedule` as it deploys | Kept apart from the schedule for its size. It checks a standby key's registration and the candidate's eligibility. It checks both halves of the vouch, ECDSA first and then ML-DSA-65 through the verifier that the vault names. The vouch is over a digest that names the key's ML-DSA-65 key and its blob's code hashes. It then stores the key's blob in that verifier's key store, which must record those hashes. |
| `SeedSchedule` | The base of `SeedRelay`, `SeedReceiver` and `OperatorSchedule` | The shared timetable of turn boundaries, draw deadlines and seed epochs. |
| `SeedRelay` | Ethereum | Proves an epoch's RANDAO value from a beacon block root, and sends it to Arbitrum. |
| `SeedReceiver` | Arbitrum | Records the relayed seeds, and answers each turn's seed. When no seed arrived, the fallback seed folds in the hash of an Arbitrum block recorded from the turn's draw deadline. |
| `LogHeads` | Arbitrum | Records the newest log head that the enclave has signed, so that the host cannot roll back or fork the log unnoticed. While turns run, the same posts are the operator's heartbeats. Each head carries both signatures, and the ECDSA one covers the ML-DSA one's hash, so no one can pair a head with another ML-DSA signature. The contract checks the ML-DSA signature only for a head that binds a signer epoch, latches a turn's assignment, or changes the release that the key holder is read from. Any other head moves only the heartbeat clock, and stores its ML-DSA signature's hash. The trading server and the members check that signature, and a caller submits it before a promotion fixes the head. |
| `ParameterVote` | Arbitrum | Stake-weighted votes of the rotation set on changes to the trading parameters. A proposal passes with more than two thirds of the votes. |
| `FaultProof` | Arbitrum | Proves that an operator's enclave signed two different histories at the same position in the log, each head with both signatures, and names the member responsible. |
| `GovernanceRecord` | Arbitrum, created by `OperatorSchedule` as it deploys | Records the `ParameterVote` over the schedule and the `FaultProof` over its vault. Only the timelock records them, and only once. The trading server mirrors only those two contracts once the record names them. |
| `ArbSys` | An interface | The interface to Arbitrum's system contract at address `0x64`. |

| Path | Contents |
| --- | --- |
| `src/pq/` | The vendored ML-DSA-65 verifier and helper, unchanged from their upstream commits with their licences, and `PqKeyStore` |
| `sstore2/`, `InterfaceVerifier/` | The verifier's two vendored dependencies, where its import paths find them without a remapping, which would change every contract's code |
| `test/` | A test file for each contract or area, with unit, fuzz and invariant tests |
| `test/helpers/` | Shared test bases, a builder for state trees and a signer of checkpoints |
| `test/mocks/` | Stand-in tokens, a contract wallet, an inbox, an `ArbSys`, a vault whose claim roots anyone sets, and a minter deployed before the emission start, for the tests and scenarios |
| `test/fixtures/` | The withdrawal and hybrid signature vectors shared with the engine, the ML-DSA-65 vectors that the verifier is held to, and recorded mainnet and Sepolia data for the seed relay |
| `test/pq/` | The verifier's gas probe, and the scripts that measured it on Anvil and Arbitrum |
| `snapshots/` | The gas of an ML-DSA check, and of a hybrid checkpoint and withdrawal, from a cold start, which CI holds the tests to |

## Testing

You need Foundry 1.8.3. Run the following from `contracts/`:

```shell
forge soldeer install
forge fmt --check
forge build
forge test
```

`forge soldeer install` installs the dependencies pinned in `soldeer.lock`, forge-std 1.17.0 and
OpenZeppelin Contracts 5.7.0, into the ignored `dependencies/` directory. It needs to run only once.
`forge test` runs the unit, fuzz and invariant tests in about five minutes of CPU time. It ends with
a line of the form `Ran <n> test suites in <time>: <n> tests passed, 0 failed, 0 skipped`.

[`foundry.toml`](foundry.toml) pins solc 0.8.36 and the `cancun` EVM version, which the vault's
transient-storage reentrancy guard needs. It also turns on the optimiser, without which the vault
exceeds the contract size limit of 24,576 bytes. The ML-DSA-65 verifier and the key store compile
apart, through the IR pipeline at 1,000,000 optimiser runs. The verifier fits the size limit under
those settings, and nothing else imports them.

The tests may read only `test/fixtures/`, the helper's code in `src/pq/f1600/`, and the engine's
`crates/core/tests/fixtures/`. The engine's fixtures hold what the engine and the contracts must
agree on: the withdrawal, entitlement and exit proofs, and the emissions released by each time.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

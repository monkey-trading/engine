# Contracts

The Solidity contracts that hold the collateral, mint MONKEY, pay stakers and choose the operator,
as a Foundry project.

The vault on Arbitrum One holds every account's collateral as USDC. The engine keeps the trading
balances and the withdrawal queue. The vault accepts deposits and pays each withdrawal that the
enclave approves, once the approval is proven against a checkpoint that the vault's checkpoint store
has accepted. The store accepts a checkpoint that the enclave signs only when it extends the last
one, was signed under the vault's current signer epoch, and is stamped within a set tolerance of the
block's time. The enclave signs each checkpoint and withdrawal with both of its keys, ECDSA and
ML-DSA-65, and each is accepted only when both signatures are the vault's signer's. Nothing proven
against a checkpoint pays until its challenge window has passed, and withdrawals and distribution
claims against checkpoints younger than a day share a cap of a tenth of the vault's USDC per rolling
24 hours, each payment counting for 24 to 25, so a watcher has time to have a false checkpoint stopped. If no checkpoint passes its
window for the exit period, anyone can start the vault's exit, which pays each account what the
latest checkpoint past its window shows it is owed. The vault is not upgradeable. None of the contracts has been
deployed to a public network yet.

## Contracts

| Contract | Where it runs | Purpose |
| --- | --- | --- |
| `Vault` | Arbitrum | Holds the USDC collateral. It takes deposits of 10 to 1,000,000,000 USDC, pays withdrawals and USDC distribution claims proven against the checkpoints its `CheckpointStore` records, gives `MonkeyMinter` the roots MONKEY claims prove against, and runs the exit if checkpoints stop. Each signer epoch's signer is a pair, the enclave's address and its ML-DSA-65 key's id, a promoted standby key's included, and every checkpoint and withdrawal carries both signatures. |
| `CheckpointStore` | Arbitrum, deployed by `Vault` | Records the checkpoints the enclave signs for the vault, and keeps each one for good with its signer and the time it was posted. Beside the state root, a checkpoint commits to the log behind it: the command prefix, the stamp of the command at its seq, the signer epoch and turn assignment it was signed under, and the command seal chain's link. It is accepted only if it extends the latest checkpoint and names it as its parent, names the vault's current signer epoch, and has a stamp no earlier than its parent's and within the tolerance set at deployment of the block's time, 15 minutes in production. It refuses a withdrawal or claim proven against a checkpoint until the checkpoint's challenge window, 60 minutes in production, has passed, and holds withdrawals and distribution claims against checkpoints younger than a day to a share of the vault's USDC per rolling 24 hours, a tenth in production, kept in hourly buckets so each payment counts for 24 to 25 hours; past it, a payment waits until its checkpoint is a day old. It gives the exit the latest checkpoint whose window has passed. The window, the share and the day are fixed at deployment. The vault deploys it at its second contract-creation nonce, where the trading server finds it. |
| `PqVerifier` | Arbitrum | Checks the ML-DSA-65 half of the enclave's signatures, over `engine.hybrid.v1` and the digest, through the pinned verifier under a fixed gas cap, the only one on the check, reading the key's blob from `PqKeyStore` by its id. The timelock points the vault at another `PqVerifier` if this one fails. |
| `PqKeyStore` | Arbitrum | Expands an ML-DSA-65 public key on chain into the blob the verifier reads, and stores it as contract code under the key's id, keccak-256 of the key, for anyone. A blob is only ever its key's expansion. |
| `ZKNOX_dilithium65` | Arbitrum, vendored | ZKNox's ML-DSA-65 verifier (ZKNoxHQ/ETHDILITHIUM `mldsa-65` at `4c370bb`), with the Keccak-f[1600] helper it binds by code hash. It is unaudited, so the vault requires its ECDSA check as well. |
| `ExitVerifier` | Arbitrum, created by `Vault` from creation code that a separate contract holds, whose code hash the vault pins | The vault's proof checker for the exit. It values accounts at the exit's root and matches deposit receipts. Anyone can preview what an account's equity and credits register with `previewClaim`, which registers nothing, so a wallet can check its proof before the exit and during it. |
| `StateTree` | A library of `ExitVerifier`, which checks the vault's proofs | Checks a proof against the engine's state root, a sparse Merkle tree hashed with keccak-256 |
| `MonkeyMinter` | Arbitrum | MONKEY's only minter, for good. It deploys the token and mints each account's proven emission entitlement less what it has minted it, counting one total per account across every vault it has followed, and never mints more in total than the engine's emission schedule has released by the block's time. The timelock names the vault whose roots mint, a vault under the same timelock, and moves it to another only once the guardian has retired the current one's signer. |
| `MonkeyToken` | Arbitrum | The capped MONKEY ERC-20 token, which only `MonkeyMinter` mints |
| `SubAccountFactory` | Arbitrum | Deploys a trader's sub-account, for anyone, at the address the engine derives from the trader's address and the sub-account's index, where the vault may already have paid it. Deploying it again changes nothing. |
| `SubAccount` | Arbitrum, cloned by `SubAccountFactory` | A sub-account: a minimal clone that pays its whole balance of a token to its owner, the trader, and nowhere else. Anyone can sweep it, and nothing changes its owner. |
| `Staking` | Arbitrum | Holds staked MONKEY, lets stakers delegate votes to operator candidates, enforces the unstaking cooldown and locks candidates' self-bonds. It records each account's stake, pending unstake and self-bond by block, and lets the dispute contracts of the vault the registry follows reserve and slash stake, a member's self-bond first for a proven fault |
| `BondEscrow` | Arbitrum | Holds the USDC bonds that challenges of the vault's checkpoints post, taking each only from a dispute contract the vault names, and returns a bond, forfeits it, or forfeits an inconclusive challenge's share and returns the rest. The dispute contract that posted a bond pays the dispute's winners from what it forfeited, and nothing else. Each kind of dispute's bond is its base bond times a multiplier: a lost or inconclusive challenge sets it to twice the one its bond was posted at, unless it is already higher, up to a cap, and restarts its halving period, and it halves after each halving period with no such challenge. It has no owner. |
| `OperatorRegistry` | Arbitrum | Registers operator candidates, chooses the rotation set at each close, and names the operator by election, by promotion or by daily turns, qualifying a candidate by the self-bond `Staking` locks now. Each admin key it names is a pair, an address and an ML-DSA-65 key, and a candidate registers one only with both halves' authorization, which `RegistrationCheck` checks: ECDSA first, then ML-DSA-65 through the verifier the vault names. It deploys `Staking`, `TurnHolding`, which walks the turns for `holdsTurn`, and `RegistrationCheck`. The timelock names the vault and the schedule it follows together, and changes them only while rotation is off and no drawn turn runs, and, but to name a first schedule, only once the guardian has retired the signer of the vault it follows. |
| `RegistryLens` | Arbitrum | A read-only, paged view of the registry, which the server reads for `/v1/operators` |
| `InputRecords` | Arbitrum | Inherited by `Staking` and `OperatorRegistry`: the count, running keccak-256 hash and block time of each event the engine mirrors from them, in the encoding `crates/core/tests/fixtures/input_records.json` holds vectors of |
| `OperatorSchedule` | Arbitrum | Records the rotation sets, draws daily turns from them by stake, and runs the liveness rule, skips, promotions and standby keys. A standby key is a pair, an address and an ML-DSA-65 key, which a promotion installs as the vault's signer. It deploys `StandbyCheck` |
| `StandbyCheck` | Arbitrum | Created by `OperatorSchedule` as it deploys, apart from it for its size: checks a standby key's registration, the candidate's eligibility and both halves of the vouch, ECDSA first and then ML-DSA-65 through the verifier the vault names, over a digest naming the key's ML-DSA-65 key and its blob's code hashes, then stores the key's blob in that verifier's key store, which must record those hashes |
| `SeedSchedule` | The base of `SeedRelay`, `SeedReceiver` and `OperatorSchedule` | The shared timetable of turn boundaries, draw deadlines and seed epochs |
| `SeedRelay` | Ethereum | Proves an epoch's RANDAO value from a beacon block root and sends it to Arbitrum |
| `SeedReceiver` | Arbitrum | Records the relayed seeds and answers each turn's seed. When no seed arrived, the fallback folds in the hash of an Arbitrum block recorded from the turn's draw deadline. |
| `LogHeads` | Arbitrum | Records the newest log head the enclave has signed, so that the host cannot roll back or fork the log unnoticed. While turns run, the same posts are the operator's heartbeats. Each head carries both signatures, and the ECDSA one covers the ML-DSA one's hash, so no one can post a head with another. The ML-DSA one is checked on chain only for a head that binds a signer epoch, latches a turn's assignment or changes the release the key holder is read from; any other head moves only the heartbeat clock and stores its ML-DSA signature's hash, for the server and the members to check and for a caller to submit before a promotion fixes it. |
| `ParameterVote` | Arbitrum | Stake-weighted votes of the rotation set on changes to the trading parameters. A proposal passes with more than two thirds of the votes. |
| `FaultProof` | Arbitrum | Proves that an operator's enclave signed two different histories at the same position in the log, each head with both signatures, and names the member responsible |
| `GovernanceRecord` | Arbitrum, created by `OperatorSchedule` as it deploys | Records, once and only by the timelock, the `ParameterVote` over the schedule and the `FaultProof` over its vault. The server mirrors only those two contracts once the record names them. |
| `ArbSys` | An interface | The interface to Arbitrum's system contract at address `0x64` |

Each contract's NatSpec comments document its rules, its events and the reasons it reverts.

While operator rotation is on, each close of a staking epoch adopts a rotation set, which takes
effect seven days and a finality margin later. A candidate is eligible with at least the
eligibility share of the votes of the listed candidates whose self-bond meets the minimum and that
hold a promotable standby key. The quorum for a close counts only the votes of the eligible
candidates that hold one, as a share of the votes for every listed candidate, so stake that votes
for no listed candidate moves neither share.
With a quorum, the set holds those
candidates weighted by their votes. A member of the previous set that is between standby keys, as
it is while it moves to a new release, is carried into the new set for about one epoch, at no more
than its current votes. Without a quorum, the close keeps the previous set, less the members that
are no longer listed under their adopted keys, are bonded under the minimum, or have no votes. The schedule draws each daily turn from the set in effect, using the seed
relayed from Ethereum for that turn. When no seed was relayed, the draw takes two calls a block
apart: the first records the block whose hash the fallback seed folds in, and the second draws.
[The security model](../docs/security-model.md#the-seed-relay) states what Arbitrum's sequencer can do to a fallback draw.

A timelock with a nonzero delay governs the vault and the registry, with the deployment's multisig
as its proposer. The timelock rotates the signing key pair, points the vault at its `PqVerifier`,
approves releases, pauses deposits or withdrawals, and switches operator rotation on and off. While rotation is off, it can install an
operator. While the registry's `rotationEnabled()` is false, only the timelock changes the vault's
release. A release belongs to the first candidate that the timelock approves it for or installs on
it. The deployment's release belongs to the deployment's operator. The registry refuses a release
for any candidate but its own. The timelock also moves the registry's parameters within the bounds
set at deployment. A guardian, which is the same multisig acting without the delay, can only pause
withdrawals for seven days and retire the signing key until the timelock installs another.

## Building and testing

You need Foundry 1.8.3. Run the following from `contracts/`:

```shell
forge soldeer install
forge fmt --check
forge build
forge test
```

`forge soldeer install` installs the dependencies pinned in `soldeer.lock`, forge-std 1.17.0 and
OpenZeppelin Contracts 5.7.0, into the ignored `dependencies/` directory. It needs to run only
once. `forge test` runs the unit, fuzz and invariant tests in about five minutes of CPU time. It
ends with a line of the form
`Ran <n> test suites in <time>: <n> tests passed, 0 failed, 0 skipped`.

[`foundry.toml`](foundry.toml) pins solc 0.8.36 and the `cancun` EVM version, which the vault's
transient-storage reentrancy guard needs. It also turns on the optimiser, without which the vault
exceeds the 24,576-byte contract size limit. The ML-DSA-65 verifier and the key store compile apart,
through the IR pipeline at 1,000,000 optimiser runs, the settings the verifier fits the limit under,
and nothing else imports them. The tests may read only `test/fixtures/`, the engine's
`crates/core/tests/fixtures/`, which hold the withdrawal, entitlement and exit proofs, and the emissions
released by each time, that the engine and the contracts must agree on, and the helper's code in
`src/pq/f1600/`.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | The contracts in the table above |
| `src/pq/` | The vendored ML-DSA-65 verifier and helper, unchanged from their upstream commits with their licences, and `PqKeyStore` |
| `sstore2/`, `InterfaceVerifier/` | The verifier's two vendored dependencies, where its import paths find them without a remapping, which would change every contract's code |
| `test/` | A test file per contract or area, with unit, fuzz and invariant tests |
| `test/helpers/` | Shared test bases, a builder for state trees and a signer of checkpoints |
| `test/mocks/` | Stand-in tokens, a contract wallet, an inbox, an `ArbSys`, a vault whose claim roots anyone sets and a minter deployed before the emission start, for the tests and scenarios |
| `test/fixtures/` | The withdrawal and hybrid signature vectors shared with the engine, the ML-DSA-65 vectors the verifier is held to, and recorded mainnet and Sepolia data for the seed relay |
| `test/pq/` | The verifier's gas probe and the scripts that measured it on Anvil and Arbitrum |
| `snapshots/` | The gas of an ML-DSA check, and of a hybrid checkpoint and withdrawal, from a cold start, which CI holds the tests to |

## Deployment

- [Deploy and rollback](../ops/runbooks/deploy-and-rollback.md#deploy-the-contracts) gives the order
  in which the timelock, the ML-DSA-65 verifier and the vault are deployed, and the checks the vault's
  constructor applies. [Install a signer's ML-DSA key](../ops/runbooks/reference.md#install-a-signers-ml-dsa-key)
  deploys a signer's key blob and checks it before the timelock installs the pair.
  [Deploy the rotation contracts](../ops/runbooks/deploy-and-rollback.md#deploy-the-rotation-contracts)
  gives the order of the log heads, the seed contracts, the schedule, the parameter vote and the fault
  proof.
- [`production-deployment.toml`](../ops/runbooks/production-deployment.toml) holds the launch
  values: the timelock's delay, the emission budget, the exit period, the claim window, the
  staleness limit, the staking epoch and cooldown, the schedule's heartbeat rule, take window, switch
  budget and bounds, and the parameter vote's windows.
- [Seed relay](../ops/runbooks/seed-relay.md#deploy-the-relay-and-receiver) gives the order in which
  the seed receiver, the relay and the schedule are deployed.
- [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) covers registering
  with the registry, elections and daily turns.

The development scenarios in `scripts/` that run on Anvil deploy these contracts to a local chain
and drive them with the trading server.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).

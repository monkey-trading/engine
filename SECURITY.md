<!-- prose-check -->
# Security policy

monkeytrading is designed to be trusted without trusting the people who run it. Its rules are public
code, and it is built to run inside a confidential-computing enclave. An enclave is a protected area
of a server. The machine that hosts the enclave cannot read or change the enclave's memory. Anyone
can replay the instructions that monkeytrading publishes, running them again to check the state it
reports.

A vulnerability can undermine any of these properties. We therefore ask you to report it privately,
and to give us time to fix it before it becomes public.

- [Reporting a vulnerability](#reporting-a-vulnerability)
- [What happens next](#what-happens-next)
- [Safe harbour](#safe-harbour)
- [Scope](#scope)
- [Supported versions](#supported-versions)
- [Bug bounty](#bug-bounty)

This policy explains how to reach us, what you can expect from us in return, and what the policy
covers. The engine applies the trading rules. The trading server runs the engine. The vault is the
contract on Arbitrum One that holds the USDC collateral.

The [security model](docs/security-model.md) states what each component of the system guarantees,
and its known limits.

## Reporting a vulnerability

Report a vulnerability through GitHub's private vulnerability reporting. Open this repository's
Security tab and choose **Report a vulnerability**. The report is visible only to you and to us. If
you would rather not use GitHub, email william.jevons@proton.me instead. We publish no PGP key.

Do not describe a vulnerability in a public issue, pull request or discussion, even in outline. Keep
the details out of an email's subject line.

A report is easiest to act on when it includes:

- the affected component, and the commit of `main` you tested;
- what an attacker can achieve, and what access they need first;
- how to reproduce it. A failing test, or a script against a local trading server, makes the
  strongest case. A log of instructions that replays to a different state from the state that the
  trading server reported is just as strong;
- whether you have a fix in mind, and whether anyone else knows of the issue;
- how you would like to be credited.

## What happens next

We aim to:

- acknowledge your report within three business days;
- tell you, within ten business days of receiving it, whether we can reproduce the issue, how severe
  we judge it, and what we plan to do;
- fix the vulnerability within 90 days of your report, or within 30 days if it is one of the
  [findings that matter most](#findings-that-matter-most);
- keep you informed until the issue is resolved.

If we conclude that a report does not describe a vulnerability, we explain why.

### Containment

Once the engine holds live funds, we contain a confirmed vulnerability according to its severity
before we fix it:

- **Critical:** we pause withdrawals through the vault's guardian, and make every affected market
  reduce-only, so that positions in it can only be reduced or closed. We do both at once. The
  guardian is a multisig that can pause the vault's withdrawals at once, without the delay that
  other changes to the vault wait for.
- **High:** we make the affected markets reduce-only. We also pause withdrawals if funds can leave
  through the flaw.
- **Medium and low:** we contain nothing, and the fix follows at the normal pace.

We keep containment in place until the fix is live. A release is a reproducible build of the trading
server's image, together with the configuration that it runs with. The vault names at most one
current release, the only release authorised to take the trading server's signing key. The vault's
timelock is a contract that delays each change it makes, and it approves each release.

A superseded release that is still running keeps signing until it hands over its keys, as
[the enclave and its keys](docs/security-model.md#the-enclave-and-its-keys) describes.

A fix to the engine or the trading server is live once its release is the vault's current release.
A deployed contract cannot be changed, so a fix to a contract is a new contract. That fix is live
once clients have moved to the new contract.

When containment affects users, we announce it at once in neutral terms, such as "security
maintenance". We give the full details when we publish the advisory. The advisory is the
public record of the vulnerability.

### Coordinated disclosure

We ask you to keep the details of a vulnerability private until a fix has shipped, or until 90 days
after you reported it, whichever comes first. Before the engine holds live funds, a fix has shipped
when it is on `main`. Once the engine holds live funds, a fix has shipped only when it is also
running in production.

If a fix cannot meet the 90-day deadline, we will tell you why before the deadline passes. We will
then agree one extension with you in writing, of at most 30 days, and keep any containment in place
until the fix is live.

We publish an advisory in this repository when the fix is live, or at the extended deadline,
whichever comes first. It describes the vulnerability, its impact and the fix, and it credits you by
name unless you would rather it did not. A Critical or High finding also receives a CVE identifier
once its advisory is published.

You are free to publish your own account from the day the fix ships. If we conclude that a report
does not describe a vulnerability, you may disclose it once we have told you so.

## Safe harbour

We will not take or support legal action against anyone who researches and reports a vulnerability
in good faith under this policy. If a third party does, we will make it known that the research was
authorised.

Good faith means:

- demonstrating a vulnerability on a trading server, chain fork or enclave that you run yourself,
  rather than on a live deployment;
- never accessing anyone else's data beyond what the engine publishes through its log and public
  API, and never changing or destroying it;
- not degrading the service for other users;
- keeping the details private, as this policy asks.

If you come across a vulnerability while using a live deployment, trade only from your own accounts,
stop as soon as you have seen the problem, and report it. To limit your risk, you may then cancel
the affected account's orders and reduce or close its positions, telling us when you do.

Until we have agreed with you how to return what the problem gained the account, including through
those orders, place no other orders on the account. Until then, also make no withdrawal that would
take the account's balance below the amount that the problem gained it.

If you are unsure whether something you plan to do is covered, ask us before you do it.

## Scope

The policy covers the code in this repository and everything built from it. The table and the rest
of this policy use these terms:

- **Checkpoint.** A checkpoint is a signed fingerprint of the whole state, which the trading server
  posts to the vault.
- **Attestation.** An attestation is a report, signed by the enclave hardware, that vouches for what
  the enclave runs.
- **Unattested certificate.** An unattested certificate is a certificate issued for the API's
  domain whose key no verified attestation names.
- **Signed answers.** The trading server signs most of its API's answers. It also signs the frames
  of a stream connection that asks for signatures. A client can therefore check that the enclave
  sent them.
- **Operator registry.** The operator registry elects the operators who run the trading server. It
  follows one vault, which the timelock names.
- **Daily turn.** Each day's assignment of one operator to run the trading server is a daily turn.
- **Log head.** A log head is a signed record of the log's latest position, which the operator in
  office posts on chain.
- **Standby.** A standby is an eligible operator candidate, ready to take over when the operator in
  office fails.
- **Parameter vote.** A parameter vote is a vote of the elected operators, weighted by stake, on a
  proposal for the engine. A proposal can change the engine's settings, approve a bug bounty award
  or make another change to the engine. The vote contract, `ParameterVote.sol`, records each
  proposal and the votes on it.
- **Slash.** A slash is a penalty that takes some or all of a stake.
- **Dispute contract.** A dispute contract settles a challenge to a checkpoint.
- **Dispute vote.** A dispute vote is a vote of MONKEY stakers, weighted by stake, that a dispute
  contract holds to settle a challenge.
- **Reservation.** A dispute contract can reserve stake for a dispute. The reservation sets that
  stake aside, so that a slash can take it.
- **Self-bond.** A self-bond is the stake that an operator candidate locks on itself.
- **Fault.** A fault is the signing of two artefacts of one signer epoch, at one sequence number,
  that cannot both be true. A signer epoch is the span in which one signing key is in force.
  `FaultProof.sol` proves a fault on chain, and it accepts five kinds of artefact:
  - a signed checkpoint, whether or not it was posted to the vault;
  - a log head, in version 1 or version 2;
  - a command seal, which is the enclave's signature over a command's link in the log;
  - an answer of the trading server, in version 2;
  - a stream frame of the trading server, in version 2.

  Two artefacts conflict when they name a different state root, a different command prefix or a
  different seal link. A seal is never compared with a prefix. A conflict strikes the signer epoch,
  which can pause the vault's withdrawals until a later epoch's checkpoint passes its window.

  A proof can also pay a reward. It pays when both artefacts carry both signature halves, the
  classical and the post-quantum, and name one member. The prover must also have committed to the
  proof, naming a recipient, in an earlier block. The reward is the member's self-bond, paid once for
  each epoch. A proof that includes a seal, or an artefact with no post-quantum half, such as a
  stream frame that no chain point signs, strikes the epoch and pays nothing.

Commands, configuration keys and output call a running trading server a node.

| Component | What it is |
| --- | --- |
| `engine-core` | The engine, the deterministic state machine that applies the trading rules. |
| `engine-node` | The trading server, which processes instructions into the engine and serves the REST API and the WebSocket stream. It publishes the log of every instruction that the engine processes, with signed checkpoints. |
| `engine-wire`, `engine-verify` and the browser verifier | The checks of signed answers and of attestations, as libraries, `engine` commands and an npm package. |
| The vault and the MONKEY token | The vault, the MONKEY token and the token's minter (`Vault.sol`, `PqVerifier.sol`, `pq/PqKeyStore.sol`, `pq/zknox/`, `pq/f1600/`, `sstore2/` at the contracts' root, `MonkeyMinter.sol`, `MonkeyToken.sol`, `ExitVerifier.sol` and `StateTree.sol`). |
| The staking contract | The contract that holds staked MONKEY, its delegations and its history (`Staking.sol`). |
| The bond escrow | The contract that holds the USDC bond posted with each challenge to a vault's checkpoints (`BondEscrow.sol`). |
| The operator contracts | The contracts that elect the operators, draw each daily turn, record log heads, promote a standby, prove operators' faults and record parameter votes (`OperatorRegistry.sol`, `OperatorSchedule.sol`, `LogHeads.sol`, `FaultProof.sol`, `ParameterVote.sol`, `RegistryLens.sol`). |
| The seed relay | The contracts and relayer that carry each daily turn's random seed from Ethereum to Arbitrum (`SeedRelay.sol`, `SeedReceiver.sol`, `SeedSchedule.sol`, and the relayer in the trading server). |
| The enclave image | The reproducible image that the trading server runs in on AMD's SEV-SNP confidential-computing hardware, and the attestation that vouches for it (`image/`). |
| `engine ct-watch` | The Certificate Transparency watcher, which runs outside the enclave and raises an alert for an unattested certificate. |

Some components need more than one line:

- **The vault's deposits and payments.** The vault holds the USDC collateral. It accepts deposits,
  pays signed withdrawals and pays USDC distributions to stakers. It also runs the
  [exit](docs/security-model.md#withdrawals-and-the-exit).
- **The vault's signatures.** Each checkpoint and withdrawal carries two signatures, one ECDSA and
  one ML-DSA-65. The vault checks the ML-DSA-65 signature through its verifier contract. That
  verifier reads each public key from a key store. It calls a vendored, unaudited ML-DSA-65 verifier
  with its Keccak-f[1600] helper.
- **The MONKEY token.** A minter contract deploys the token, is its only minter, and mints MONKEY
  against the vault's checkpoints.
- **The staking contract** accepts slashes only from the dispute contracts of the vault that the
  operator registry follows.
- **The bond escrow.** When a challenge is lost or inconclusive, the escrow pays the dispute's
  winners from the part of the challenger's bond that is forfeited.
- **The operator contracts** promote a standby when the operator in office fails.

The [security model](docs/security-model.md) states what each of these components guarantees, and
its known limits.

monkeytrading has not launched, and none of these components holds real funds. The contracts and the
image are in scope as they are published here. Test deployments of the contracts exist on Arbitrum
Sepolia. The `SeedRelay` contract has a test deployment on Ethereum Sepolia. No contract is deployed
on a mainnet. The image has run on SEV-SNP hardware only on a test host, against a local chain.

Crypto prices come live from Coinbase and Kraken. The vendors for the other markets, and the worker
that signs benchmark interest rates from their publishers, have been tested only against local
stand-ins.

### Findings that matter most

The findings that matter most let someone:

- take funds they are not owed;
- execute an order at a price the rules do not allow;
- make the state the trading server reports differ from the state its published log replays to;
- forge or reuse a signature that the enclave makes;
- read or alter what the enclave holds, from the machine it runs on;
- halt the engine with a request that any client can send.

### Findings that start from an operator's key

The operator runs the trading server and signs its administrative instructions with the operator's
key. The engine is designed not to trust the operator, or the machine the trading server runs on. It
checks what it accepts from that machine's clock, disk and network, except where a known limit in
the security model says otherwise. Whoever runs the trading server cannot:

- change or add an entry in the published log without detection. An on-chain anchor is a record
  of the log that the chain holds, such as a posted log head. An on-chain anchor limits how far the
  log can be truncated, as [the published log](docs/security-model.md#the-published-log) describes;
- have the enclave sign a state that its rules do not produce;
- act for an account without its owner's signature;
- credit an account with funds that no deposit brought in;
- pay out funds that the engine did not approve.

A finding that needs an operator's key or credentials to be compromised first is out of scope. It
is in scope when it breaks one of these guarantees, or gets past one of the engine's checks.

The operator's key can move trading settings only within limits, which the security model's section
[Trading rules and the operator's bounds](docs/security-model.md#trading-rules-and-the-operators-bounds)
lists. A change beyond those limits is in scope too.

These guarantees concern whoever runs the trading server. The vault trusts the signing key that its
timelock chooses, as [the vault's governance](docs/security-model.md#the-vaults-governance)
describes.

### Out of scope

- Volumetric denial of service, meaning attacks that work only by flooding the API or the network
  with traffic.
- Holding every connection or every subscriber place that the API allows. A few client addresses
  can do this, as the paragraphs after this list explain.
- Social engineering of anyone involved with the project.
- Reorganisations of Arbitrum One that undo a block finalised on Ethereum, which is what the chain's
  `finalized` tag reports.
- Vulnerabilities in third-party services, such as the venues and benchmark publishers that supply
  data, the Arbitrum network, the USDC contract and the enclave hardware. Report those to their
  owners. How the engine handles what these services send it, including a venue that quotes a false
  price, is in scope.

Each stream connection holds a subscriber place. So does each request for the benchmark schedule,
which lists the coming financing rollovers for the operator's benchmark worker. Such a request can
wait up to 5 seconds for the schedule to change, and it holds its place until it is answered.

The production configuration lets one client address hold 32 connections. Sixteen addresses can
therefore hold all 512 connections, and 8 can hold all 256 subscriber places. A few addresses can
then keep every other client out of the API for as long as they hold their connections and places.
An IPv6 client is counted by its /64 network.

The trading server raises the Warning alert `api_connections_full` while all 512 connections are
taken. It raises `api_subscribers_full` while all 256 subscriber places are taken.

### What counts as a new finding

Each section of the [security model](docs/security-model.md) states what one component guarantees,
then its known limits. A report that rests only on a limit stated there, in an open issue or in a
`TODO` in the code is not a new finding. Its details still remain private under the disclosure
timeline above. A way around a check that exists is a new finding.

## Supported versions

monkeytrading has not launched and has no releases. Only the latest commit on `main` is supported,
so please check that an issue still reproduces there before you report it.

## Bug bounty

We reward valid reports of vulnerabilities in the components in scope. The rewards are paid only
from the USDC that the engine distributes once people trade on it. The project holds no fund for
them.

An award is approved by a stake-weighted vote, and queued in the engine's state. The house is the
engine's own account, which takes the other side of every trade. The engine distributes USDC from
the house to the operator and the stakers after each staking period ends. A staking period is a
day at launch.

A distribution pays out part of the house's net asset value above a reserve. That reserve is the
liquidity floor. The amount that one distribution can pay out is its distributable excess.
[MONKEY staking and distributions](docs/security-model.md#monkey-staking-and-distributions) in the
security model describes the distributions.

Each staking period's distribution credits the award queue ahead of the operator's and stakers'
shares, up to a cap. An award is paid only from USDC that the engine has earned. Every award is the
amount that the scale below states for the finding's severity. The only judgement in an award is
therefore the severity, which we grade by the rules below.

Reports go through the channels in [Reporting a vulnerability](#reporting-a-vulnerability), and
the response times, containment and disclosure rules above apply to them unchanged.

### What the bounty covers

The bounty covers each component in the [scope](#scope) table. A finding is rewarded for the
component whose code or deployment it breaks:

| Component | A finding in scope |
| --- | --- |
| `engine-core` | A way to break a trading rule, the state that an instruction produces, or a guarantee in the [security model](docs/security-model.md#trading-rules-and-the-operators-bounds). |
| `engine-node` | A way to make the trading server publish, sign or serve what its log does not support, or to get past one of its checks. Also a way to halt it with a request from a client. |
| `engine-wire`, `engine-verify` and the browser verifier | A signed answer or an attestation that a verifier accepts and should reject, or the reverse. |
| The vault and the MONKEY token | A way to take, freeze or mint funds, against the contracts' rules. |
| The staking contract | A way to take or freeze staked MONKEY or a distribution, or to move the votes that stakers delegate to candidates, against the contract's rules. |
| The bond escrow | A way to take or freeze a bond, or to change the bond amount that a challenge must post, against the contract's rules. |
| The operator contracts | A way to elect an operator, draw a daily turn, promote a standby, prove a fault or cast a vote, against the contracts' rules. |
| The seed relay | A way to forge, bias or withhold a daily turn's seed. |
| The enclave image | A flaw in what the image's code and build give the enclave, such as a key, clock or disk guarantee that `docs/enclave.md` states. |
| `engine ct-watch` | A way to make the watcher miss or invent an unattested certificate. |

Findings in the staking contract include these examples:

- a slash or reservation by anyone but a dispute contract of the vault that the operator registry
  follows;
- a slash for a dispute vote beyond that vote's own reservation, or beyond what its dispute
  contract reserved;
- a slash that takes the same stake twice;
- a slash that leaves totals, delegations, votes or a self-bond lock inconsistent.

A proven fault's slash of a self-bond needs no reservation, and may take stake that a dispute
contract reserved for a dispute vote. Both are by design.

Findings in the bond escrow include these examples:

- a bond posted by anyone but a dispute contract of the escrow's vault;
- a bond settled or paid out by a contract other than the one that posted it;
- a payment beyond the amount forfeited from a bond;
- a return, forfeit or payout after which the escrow holds anything other than its open bonds,
  unpaid forfeits and unclaimed credits.

The contracts and the image are in scope as published in this repository, before they are deployed.
We grade a contract finding by the funds the contract is designed to hold at launch.

### What it does not cover

The [out of scope](#out-of-scope) list above applies, and so does
[what counts as a new finding](#what-counts-as-a-new-finding). The bounty also does not cover:

- a finding that rests on a known limit in the security model, an open issue or a `TODO` in the
  code;
- a finding that needs an operator's key, or another credential, to be compromised first, except as
  [findings that start from an operator's key](#findings-that-start-from-an-operators-key)
  describes;
- the development-only parts: the mock TEE, mock custody and mock feed providers, the `short-turns`
  feature, the dev configurations, and the keys that `config/test-keys.toml` lists as published. The
  mock TEE is a stand-in for the enclave hardware. The `short-turns` feature shortens each daily
  turn to five minutes;
- `research/`, `agents/`, `docs/`, tests and scripts, unless a flaw there reaches a component in
  scope;
- the output of an automated scanner with no demonstrated effect;
- a missing hardening measure with no path to an effect;
- a vulnerability in a dependency that the engine's use of it does not reach.

### Who can be paid

You can be paid for a report if:

- it is the first report of the issue. A later report of the same issue is credited, and not paid;
- we can reproduce the issue;
- you followed the [safe harbour](#safe-harbour) when you found the issue and sent the report, and
  you kept the issue private as this policy asks;
- you are not a maintainer, an employee or contractor of the project, or anyone paid to write,
  review or audit the code in question;
- you give an address on Arbitrum One from which you will claim the award;
- you make no demand for payment, or for more than the scale states, as a condition of reporting
  or of keeping a report private.

Several reports with one root cause are one finding, paid once at the highest severity among them.
A fix you send is welcome, and does not change the payout.

### Severity and awards

We grade severity by what an attacker achieves, and not by how hard the finding was to make, using
the same grades as the project's
[code review severity guide](agents/skills/agent-code-review/references/severity.md). The grade is
the one whose description fits the worst effect a realistic attacker can reach:

| Severity | What an attacker achieves | Award |
| --- | --- | --- |
| Critical | Funds are lost, frozen or taken. That covers USDC in the vault, MONKEY minted that is not owed, and a claim paid that is not owed. Or a state is forged. The trading server reports a state that its log does not replay to, or the enclave signs a state that the rules do not produce. A signature may also be forged or reused. Or a key is controlled. The enclave's keys are read or altered from its host, or someone takes over the vault's signing key, timelock or guardian, or an operator's election. | 250,000 USDC |
| High | The finding causes wrong behaviour on a realistic path, but takes no funds. An order executes at a price the rules do not allow. A request that any client can send halts the engine. An effect is lost or duplicated after a restart. Funds are frozen for a time without our action. One of the engine's checks is bypassed, or a limit on the operator is exceeded. | 50,000 USDC |
| Medium | The finding causes wrong behaviour on an edge path, a failure that nobody would notice, or a refusal of service to one account. | 10,000 USDC |
| Low | The finding is a weakness with no effect on behaviour, such as a hardening gap that needs another flaw to matter. | 1,000 USDC |

When a finding fits two rows, it takes the higher one. We grade a finding down one row when it needs
a condition that an attacker cannot bring about, and we say so in our reply. An example is the
holder of a key choosing to act against its own interest.

The [findings that matter most](#findings-that-matter-most) are graded as follows:

- Critical: taking funds, a reported state that differs from the replayed log, a forged or reused
  enclave signature, and reading or altering what the enclave holds.
- High: an order at a price the rules do not allow, and a halt by a request that any client can
  send. Either is Critical if it also takes funds.

### How an award is decided and paid

The rotation set is the group of elected operators who take daily turns running the trading server.
An award is decided and paid in these steps:

1. We grade the finding within the ten business days that [What happens next](#what-happens-next)
   gives, and tell you the grade and the reasons for it.
2. If you disagree, send evidence of a worse effect within ten business days, and we regrade it
   once. Our regrade is final.
3. After the fix has shipped and the advisory is published, a member of the rotation set proposes
   the award on the vote contract. The proposal names your address, the final grade, the scale's
   amount for that grade and the advisory's identifier. Any member may propose an award, and we
   propose one for every finding graded under this policy once its advisory is published. No
   proposal is made while the finding is private, so a vote never reveals a live finding.
4. The rotation set votes, weighted by the stake delegated to its members. The proposal passes once
   more than two thirds of the weight votes for it, as every parameter vote does. A passed proposal
   applies seven days after it is logged. The operator cannot register an award by an instruction
   that it signs alone. A vote can also take the fast path, which tightens a setting at once. The
   fast path rejects an award.
5. The engine adds the award to its queue with the amount the scale states for the grade, and
   rejects any other amount. It awards each advisory once, and rejects a second award that names an
   advisory already awarded. The queue and each award are public in the log and in the API.
6. Each staking period's distribution credits the queue first, oldest award first. It then splits
   the rest of the excess between the operator and the stakers. Awards take at most 5% of a staking
   period's distributable excess, and never more than 50,000 USDC.
7. If a staking period's distribution cannot credit an award in full, the award stays at the front
   of the queue with the rest of its amount.
8. Each credit goes to your address as a distribution entitlement. A distribution entitlement is
   the amount that the vault lets your address claim. You claim it from the vault with a proof, as a
   staker claims a distribution.
   Nothing reaches your address until you claim.
9. We credit you in the advisory as [Coordinated disclosure](#coordinated-disclosure) describes.

A report is paid only from distributions that the engine has earned. A staking period distributes
nothing while nobody is staked. It also distributes nothing while the house's net asset value is at
or below the liquidity floor. An award waits in the queue until a staking period's distribution can
credit it.

Anyone can check the queue's state and each credit by replaying the log. Anyone can also check each
claim against a checkpoint's state root. The state root is the fingerprint of the state that the
checkpoint commits to.

The vote is only as independent as its weights. At launch the rotation set's stake is largely the
project owner's, so the owner's votes decide which reports are awarded. Whoever votes, the engine
enforces these rules:

- each grade's award is the scale's amount;
- no advisory receives more than one award;
- each staking period's distribution credits awards up to the cap;
- the queue is credited in order;
- a credited award is final.

If the vault's permanent exit starts, any part of an award already credited to your address ranks
with the stakers' distributions in the exit. You claim it as they do. The part still in the queue
when the exit starts is lost.

The scale is fixed in the engine's rules. A vote may move the cap's share to between 5% and 20% of a
staking period's distributable excess. A vote may also move the cap's maximum to between 50,000 and
250,000 USDC. The operator cannot change the scale or the cap, or register an award, by an
instruction that it signs alone.

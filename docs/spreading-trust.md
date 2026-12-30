<!-- prose-check -->
# Spreading trust beyond the launch operator

This page describes where monkeytrading stands at launch and the direction that the project
intends to take. It is a vision and not a roadmap. It names no dates and makes no promise. It
describes each stage by the conditions that mark it, rather than by a date.

## Where the project stands at launch

monkeytrading is built so that a trader can check the trading server's log, its checkpoints and its
signed answers instead of trusting them. The enclave runs published code, and the log is public. A
checkpoint is a fingerprint of the whole state that the enclave signs.
[The security model](security-model.md) states each guarantee and its limits.

The machinery that lets several independent parties share the remaining trust is built. It consists
of operator elections, daily turns, fault proofs, replay disputes, parameter votes and watchers. At
launch, however, one organisation fills every role in it. This page calls that organisation the
launch operator.

At launch, the launch operator:

- controls every member of the rotation set. The rotation set is the group of operators who take the
  daily turns at running the trading server;
- holds the stake that decides price challenges. A price challenge is the vote that judges whether
  a logged price was false. The launch operator also decides parameter votes, because only the
  members of the rotation set cast them and it controls every member;
- holds the multisig that proposes changes through the timelock and acts as the vault's guardian.
  [The next section](#what-the-multisig-can-do) lists its powers;
- runs the project's watchers, on infrastructure that is separate from the operators'. A watcher is
  a separate process that replays the published log and checks every checkpoint against it.

For a trader, this has four consequences.

First, the checks in [Verifying the trading server](verifying.md) work as they do at any other
time. Every trader can replay the log and check each signed answer. If 14 days pass after the
posting of the latest checkpoint whose challenge window has passed, anyone can start the vault's
exit. Each account can then claim, within 30 days, what the latest settled checkpoint proves it is
owed.

If the USDC left after the exit's refunds and the held deposits' principal falls short, each
trader's claim is paid the same fraction of its amount. Distribution claims are paid only from what
is left once the traders' claims are paid in full.

The exit protects a trader when checkpoints stop. Checkpoints keep posting while withdrawals are
paused, so a pause does not bring the exit due.

Second, a fault proof or a challenge catches a fault only when a watcher notices it and submits a
proof. At launch, the watchers that the project runs are the launch operator's own. They are
operationally independent, because they have their own servers and keys. They are not independent in
control.

Third, an operator can delay or refuse requests for as long as it stays named. It stays named by
each day's draw, by a skip or a promotion, or, when nobody draws the next turn, as the member before
it. No proof covers censorship or delay. With one organisation behind every operator, a change of
turn does not change who is in control.

Fourth, a price challenge gives no independent check, because the launch operator's stake decides
the vote. A trader who relies on the system therefore relies on the launch operator to behave
honestly.

The proofs and the exit limit what the trading server's keys alone could do. They do not limit the
multisig. The timelock's three days are shorter than the 14-day exit period, so the multisig can use
any power in the next section before an exit could start. The proofs and the exit therefore do not
remove the need for that trust.

## What the multisig can do

The multisig proposes changes through the timelock, the contract that delays each change by three
days at launch. Through the timelock, the multisig can:

- install the vault's signing key. A key that the multisig installs can sign any state root, and so
  authorise any withdrawal and any MONKEY claim. The vault checks the key as follows:
  - While rotation is on, the vault accepts only the key that the member holding the turn
    registered. No contract checks that this key belongs to an enclave;
  - While rotation is off and no drawn turn names an operator, the vault accepts any key;
  - Once turns have been drawn, the vault accepts any key only after they end. The multisig must
    then either install an operator, or retire the key as guardian and name a new schedule that has
    drawn no turn;
  - While rotation is off, the multisig also names the release that holds the signing key;
- approve the release of each operator candidate, and delist a candidate. A delisted candidate is
  drawn for no later turn, and it is never skipped or promoted to. The next rotation set that the
  registry adopts leaves it out;
- replace the contract that seeds the draws with one that chooses each turn's member;
- turn rotation on or off. Once rotation is off, no turn is drawn, and the turns already drawn end
  within two turns. The multisig can then install an operator of its choice. That operator's
  instructions change the parameters in place of votes, within the limits and notices that [the
  security model](security-model.md#trading-rules-and-the-operators-bounds) describes;
- change the rules by which a price challenge is judged, within limits fixed at deployment:
  - each asset class's tolerance can be set from 1 to 500 basis points, which are hundredths of a
    percent;
  - the time window around a quote can be set from one second to five minutes either side;
  - a wider tolerance lets a false price pass;
  - a narrower tolerance lets a challenge of an honest price succeed. That strikes the signer epoch
    of the checkpoint that logged the price, which retires the vault's signing key and pauses
    withdrawals and claims. It also gives the challenger the self-bond of the member who held that
    turn;
- replace the contract that checks the post-quantum ML-DSA signatures that the contracts verify.
  Each such signature is sent with a classical ECDSA signature. A contract that accepts any ML-DSA
  signature leaves only the ECDSA signature checked. A contract that rejects every one stops
  checkpoints, withdrawals, operator and standby registrations, and the fault proofs and log heads
  that carry them;
- hold withdrawals and distribution claims paused until it lifts the pause, and pause deposits in
  the same way;
- point MONKEY's minter at another contract, once the guardian has retired the signing key. A
  contract that answers forged state roots lets the multisig mint all the MONKEY that the emission
  schedule has released and nobody has claimed, whoever holds the turn;
- name a dispute contract of its choice, which nothing removes. Such a contract can:
  - take any staker's staked or unstaking MONKEY that no other dispute contract has reserved, and
    any member's locked self-bond;
  - hold any checkpoint that is still inside its challenge window, and with it every later one, for
    as long as it likes, so that nothing proven against them is paid;
  - strike any signer epoch. Each signing key that the vault installs starts a new signer epoch.
    Striking the current signer epoch, or any strike that rejects a checkpoint, retires the signing
    key and pauses withdrawals and claims.
- choose the contract that verifies the replay dispute game's proofs, and the record of the program
  that each release runs. Once the vault names the game, these choices decide how each replay
  dispute ends;
- change the timelock's own delay and roles, after the current delay.

As the guardian, the multisig can act with no delay. It can pause withdrawals and distribution
claims for seven days, and pause them again as soon as a pause ends. It can also retire the signing
key. Retiring stops withdrawals and checkpoints until the timelock installs another key. It stops
claims until that key's first checkpoint settles.

## The three stages

The stages describe a direction, and none is tied to a date. The aim is to move from each stage to
the next as independent parties take up the roles.

### At launch

The launch operator fills every role, as [Where the project stands at
launch](#where-the-project-stands-at-launch) describes. The fault proofs and the watcher software
are in place. The replay dispute game is deployed, and it holds no checkpoint until the vault's
timelock names it.

### Shared

The system is shared when these conditions hold:

- The rotation set has at least two independent members. Independent members are separate
  organisations with their own keys, servers and stake.
- At least two independent watchers are running. A watcher that is down looks the same as one that
  is quiet. This stage therefore also needs a way for a watcher to show that it is checking.
- Stakers that the launch operator does not control hold more than half of all staked and
  unstaking MONKEY.
  Members that it does not control also hold more than a third of the rotation set's weight. The aim
  is for MONKEY emissions to widen the stake over time, as traders earn MONKEY and stake it.

A price challenge is upheld when the revealed weight reaches 20% of all staked and unstaking MONKEY.
More than half of that weight must also say that the price was outside its tolerance. At this stage,
stakers that the launch operator does not control can meet both conditions without its vote, and
against it.

A dispute contract that the multisig names can reserve those stakers' stake before they vote, so
that they cannot vote.

The multisig can also change the tolerances by which a challenge is judged, making them wider or
narrower.

While parameter votes govern, the launch operator cannot pass one without the vote of a member that
it does not control. Delisting every such member removes that protection. The registry leaves them
out of the next rotation set that it adopts.

With the launch parameters, that set takes effect between about eight days and about three weeks
after the delisting takes effect. The multisig can shorten this by changing the parameters. The
launch operator can then pass parameter votes alone.

While the launch operator holds the multisig, it keeps every power that [What the multisig can
do](#what-the-multisig-can-do) lists. It can also take every turn with its own members, about two
turns after a delisting or a new seed contract takes effect. A turn by a member that the launch
operator does not control changes who is in control of the trading server only until then.

A watcher that an operator does not control can prove two conflicting histories that one operator
signed, or input counters that the contracts contradict. A checkpoint whose state root alone is
false can be struck only once the vault names the replay dispute game.

### Open

The system is open when these conditions hold:

- The threshold of the multisig that proposes through the timelock and acts as guardian cannot be
  met without signers who are independent of the launch operator.
- The guardian can only pause. Retiring a signing key is left to the strikes of the dispute
  contracts, and to the timelock replacing the key after its delay.

The launch vault fixes the guardian's power to retire the signing key. Reaching this stage
therefore needs a new vault.

At this stage the launch operator cannot use alone any power that
[What the multisig can do](#what-the-multisig-can-do) lists, pausing included.

A guardian pause lasts seven days, and the guardian cannot extend a pause while it runs. It can
pause again once a pause ends. The timelock, after its delay, can hold withdrawals and distribution
claims paused until it lifts the pause. A strike that rejects a checkpoint, or strikes the current
signer epoch, also pauses withdrawals and claims until a checkpoint of a later epoch settles.

## How anyone can take part

Three of the roles that the launch operator fills at launch are open to anyone who meets their
requirements.

- **Stand for election as an operator.** An operator registers a candidacy with a self-bond in
  staked MONKEY, an admin key pair and a release that the timelock approves. Stakers then delegate
  to the candidates.

  [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) gives the steps.
  [Elections and daily turns](security-model.md#elections-and-daily-turns) states what an election
  guarantees. At launch, the timelock that approves a candidate's release is in the launch
  operator's hands.
- **Run a watcher.** A watcher holds none of the operator's keys. It replays the published log and
  checks each checkpoint, and it can submit a proof of a fault and claim a reward.
  [Running a watcher](../ops/runbooks/watcher.md) gives the requirements, the configuration and the
  command, and [Fault proofs](security-model.md#fault-proofs) describes what a proof can show.
- **Stake and vote.** Anyone who holds MONKEY can stake it and delegate it to a candidate. The
  stake delegated to a candidate sets its weight in elections.

  Once the candidate is in the rotation set, the stake delegated to it when the set was adopted also
  sets its weight in the [parameter votes](security-model.md#parameter-votes) that change the rules.
  A staker can vote in price challenges with `engine vote`, a command of the `engine` program, as
  the watcher runbook describes.

Anyone can check the trading server's work without taking a role.
[Verifying the trading server](verifying.md) gives each check with its commands.

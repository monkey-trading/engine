<!-- prose-check -->
# Spreading trust beyond the launch operator

This page describes where monkeytrading stands at launch and the direction that the project
intends to take. It is a vision and not a roadmap. It names no dates and makes no promise. It describes each
stage by the conditions that mark it, so that anyone can see how far the project has come by
checking those conditions.

- [Where the project stands at launch](#where-the-project-stands-at-launch)
- [The three stages](#the-three-stages)
- [How anyone can take part](#how-anyone-can-take-part)

## Where the project stands at launch

monkeytrading is built so that no single party has to be trusted for most of what matters. The
enclave runs published code, and the log is public. A checkpoint is a fingerprint of the whole state
that the enclave signs. The vault lets every account recover its funds if the trading server stops.
[The security model](security-model.md) states each guarantee and its limits.

The machinery that lets several independent parties share the remaining trust is built. It consists
of operator elections, daily turns, fault proofs, replay disputes, parameter votes and watchers. At
launch, however, one organisation fills every role in it. This page calls that organisation the
launch operator.

At launch, the launch operator:

- runs every operator, so that each member of the rotation set is the launch operator. The rotation
  set is the group of operators who take the daily turns at running the trading server;
- holds the majority of the staked MONKEY that decides elections and parameter votes;
- holds the guardian multisig. The guardian is the vault's emergency role, and it can pause
  withdrawals for seven days and retire the signing key;
- runs the watchers, on infrastructure that is separate from the operators'. A watcher is a separate
  process that replays the published log and checks every checkpoint against it.

For a trader, this has three consequences. First, the checks described in
[Verifying the trading server](verifying.md) work as they do at any other time. Every trader can
replay the log, check each signed answer and exit through the vault.

Second, the parts of the system that wait for an independent party to notice a fault have no such
party yet. A watcher that the launch operator runs is operationally independent, because it has its
own servers and its own keys. It is not independent in control.

Third, a day's turn bounds how long any one operator can mistreat requests. With one organisation
behind every operator, a change of turn does not change who is in control. A trader who relies on
the system therefore relies on the launch operator to behave honestly. The proofs and the exit limit
what a dishonest launch operator could do, and they do not remove the need for that trust.

## The three stages

The stages describe a direction. Each is marked by conditions that anyone can check, and none is
tied to a date. The aim is to reach each stage when its conditions hold.

### At launch

Every role is filled by the launch operator, as the previous section describes. Every proof and
every watcher is in place, so that the system is ready for other parties to fill the roles.

### Shared

The system is shared when these conditions hold:

- The rotation set has at least two independent members. Independent members are separate
  organisations with their own keys, servers and stake.
- At least two independent watchers are running, and each reports a healthy heartbeat. A heartbeat
  is a signed message that a watcher publishes at regular intervals to show that it is checking.
- The launch operator's stake is no longer a majority. The aim is for MONKEY emissions to widen the
  stake over time, as traders earn MONKEY and stake it.

At this stage no single party decides an election or a vote alone. A fault by one operator can be
caught by a watcher that the operator does not control. A turn by another member also changes who is
in control of the trading server.

### Open

The system is open when these conditions hold:

- The guardian multisig has signers who are independent of the launch operator.
- The guardian only pauses. Retiring a signing key is left to fault proofs and to the vault's
  timelock, the contract that delays every change to the vault by a fixed period.

At this stage no emergency power rests with one party. Pausing is the only action that a few signers
can take at once, and a pause lasts at most seven days and cannot be extended.

## How anyone can take part

Each role that the launch operator fills at launch is open to anyone who meets its requirements.

- **Stand for election as an operator.** An operator registers a candidacy with a self-bond in
  staked MONKEY, an admin key and a release that the timelock approves. Stakers then delegate to the
  candidates. [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) gives the
  steps, and [Elections and daily turns](security-model.md#elections-and-daily-turns) states what an
  election guarantees.
- **Run a watcher.** A watcher holds none of the operator's keys. It replays the published log and
  checks each checkpoint, and it can submit a proof of a fault and claim a reward.
  [Running a watcher](../ops/runbooks/watcher.md) gives the requirements, the configuration and the
  command, and [Fault proofs](security-model.md#fault-proofs) describes what a proof can show.
- **Stake and vote.** Anyone who holds MONKEY can stake it and delegate it to a candidate. The
  stake that a candidate holds sets its weight in elections. It also sets the candidate's weight in
  the [parameter votes](security-model.md#parameter-votes) that change the rules, once the candidate
  is in the rotation set. A staker can also vote in price challenges with `engine vote`, as the
  watcher runbook describes.

Anyone can also check the claims on this page without taking a role. [Verifying the trading
server](verifying.md) gives each check with its commands.

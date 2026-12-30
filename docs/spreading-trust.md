<!-- prose-check -->
# Spreading trust beyond the launch operator

This page describes where monkeytrading stands at launch and the direction that the project
intends to take. It is a vision and not a roadmap. It names no dates and makes no promise. It
describes each stage by the conditions that mark it, rather than by a date.

## Where the project stands at launch

monkeytrading is built so that a trader can check the trading server's work instead of trusting it.
The enclave runs published code, and the log is public. A checkpoint is a fingerprint of the whole
state that the enclave signs. [The security model](security-model.md) states each guarantee and its
limits.

The machinery that lets several independent parties share the remaining trust is built. It consists
of operator elections, daily turns, fault proofs, replay disputes, parameter votes and watchers. At
launch, however, one organisation fills every role in it. This page calls that organisation the
launch operator.

At launch, the launch operator:

- controls every member of the rotation set. The rotation set is the group of operators who take the
  daily turns at running the trading server;
- holds the majority of the staked MONKEY. That stake decides elections, parameter votes and price
  challenges. A price challenge is the vote that judges whether a logged price was false;
- holds the multisig that governs the vault. The multisig proposes every change to the vault through
  the timelock, and each change waits three days at launch. These changes include installing a
  signing key and approving the release of each operator candidate;
- holds the guardian role, which is the same multisig. The guardian is the vault's emergency role.
  It can pause withdrawals and distribution claims for seven days, and it can retire the signing
  key, in both cases with no delay;
- runs the project's watchers, on infrastructure that is separate from the operators'. A watcher is
  a separate process that replays the published log and checks every checkpoint against it.

For a trader, this has four consequences.

First, the checks in [Verifying the trading server](verifying.md) work as they do at any other
time. Every trader can replay the log and check each signed answer. If no checkpoint passes its
challenge window for 14 days, anyone can start the vault's exit, and every account can then claim
through it.

Second, a fault proof or a challenge catches a fault only when a watcher notices it and submits a
proof. At launch, the watchers that the project runs are the launch operator's own. They are
operationally independent, because they have their own servers and keys. They are not independent in
control.

Third, a day's turn bounds how long any one operator can delay or refuse requests. With one
organisation behind every operator, a change of turn does not change who is in control.

Fourth, a price challenge gives no independent check, because the launch operator's stake decides
the vote. A trader who relies on the system therefore relies on the launch operator to behave
honestly. The proofs and the exit limit what a dishonest launch operator could do. They do not
remove the need for that trust.

## The three stages

The stages describe a direction, and none is tied to a date. The aim is to move from each stage to
the next as independent parties take up the roles.

### At launch

The launch operator fills every role, as the previous section describes. Every fault proof, dispute
and the watcher software is in place, so that the system is ready for other parties to fill the
roles.

### Shared

The system is shared when these conditions hold:

- The rotation set has at least two independent members. Independent members are separate
  organisations with their own keys, servers and stake.
- At least two independent watchers are running. Each watcher publishes a signed heartbeat at
  regular intervals, which shows that the watcher is checking the log.
- The launch operator's stake is no longer a majority. The aim is for MONKEY emissions to widen the
  stake over time, as traders earn MONKEY and stake it.

At this stage no single party decides an election or a vote alone. A fault by one operator can be
caught by a watcher that the operator does not control. A turn by another member also changes who is
in control of the trading server.

### Open

The system is open when these conditions hold:

- The guardian multisig has signers who are independent of the launch operator.
- The guardian only pauses. Retiring a signing key is left to fault proofs and to the vault's
  timelock. The timelock is the contract that delays each governance change to the vault, by three
  days at launch.

At this stage no emergency power rests with one party. A guardian pause lasts seven days, and the
guardian cannot extend a pause while it runs. Only the timelock, after its delay, can hold
withdrawals paused for longer.

## How anyone can take part

Three of the roles that the launch operator fills at launch are open to anyone who meets their
requirements.

- **Stand for election as an operator.** An operator registers a candidacy with a self-bond in
  staked MONKEY, an admin key and a release that the timelock approves. Stakers then delegate to the
  candidates. [Standing as an operator candidate](../ops/runbooks/operator-candidate.md) gives the
  steps, and [Elections and daily turns](security-model.md#elections-and-daily-turns) states what an
  election guarantees. At launch, the timelock that approves a candidate's release is in the launch
  operator's hands.
- **Run a watcher.** A watcher holds none of the operator's keys. It replays the published log and
  checks each checkpoint, and it can submit a proof of a fault and claim a reward.
  [Running a watcher](../ops/runbooks/watcher.md) gives the requirements, the configuration and the
  command, and [Fault proofs](security-model.md#fault-proofs) describes what a proof can show.
- **Stake and vote.** Anyone who holds MONKEY can stake it and delegate it to a candidate. The
  stake that a candidate holds sets its weight in elections. Once the candidate is in the rotation
  set, the stake also sets its weight in the [parameter votes](security-model.md#parameter-votes)
  that change the rules. A staker can vote in price challenges with `engine vote`, a command of the
  `engine` program, as the watcher runbook describes.

Anyone can also check the claims on this page without taking a role. [Verifying the trading
server](verifying.md) gives each check with its commands.

<!-- prose-check -->
# Proving engine-core's commands in a zkVM on CPUs

The trading server records every command in a public log, which anyone can replay. A replay dispute
settles a disagreement about the state that the log produces. The two sides halve the range of
disputed commands in rounds, until they agree on the state before one command and disagree on the
state after it. A proof of that command then shows which of the two claimed states is right.

This study measures what that proof costs to make on CPUs and to check on chain. It also measures
whether a dispute can settle while withdrawals are held.

- [The answer](#the-answer)
- [Recommendation](#recommendation)
- [Results](#results)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

## The answer

The proof comes from a zkVM, a virtual machine that runs an ordinary program and produces a proof
that the program ran correctly. Anyone can check that proof without running the program again. The
study tried two zkVMs, SP1 6.10.0 and RISC Zero 3.2.0, which both run RISC-V programs. The program
that a zkVM runs is called its guest.

The state is made of entries, such as an account, an order or a market, and each entry is stored as
one or more leaves of a Merkle tree. The state root is the root of that tree, a 32-byte fingerprint
of the entire state. A witness holds the entries that a command reads, with the part of the tree
that holds the paths from their leaves to the root.

Here the guest is the step, which applies one command to the state. The step takes three inputs: the
state root before the command, called the parent root; the command; and a witness. Its main output
is the state root after the command, called the post-state root.

The step is built from `engine-core`, the crate that holds the engine's trading rules, in this
repository's source. Both zkVMs run the step. One patch adds functions that
expose the leaf writes from which a state root is computed. The patch changes no trading rule and no
root.

**SP1 needs 5.3 to 6.7 times fewer CPU-hours per step.** At 100,000 accounts, a typical command's
step takes 21 to 36 million cycles in SP1 and 92 to 217 million user cycles in RISC Zero. A cycle is
each zkVM's own unit of work, so the two counts are not directly comparable. A CPU-hour is one hour
of one hardware thread's time. The proofs ran on the SEV-SNP test host, the server on which the
project tests AMD's confidential-computing hardware.

Margin is the collateral that an account's positions require. An account's equity is its balance
plus the profit or loss on its open positions. Its close-out level is half the margin that its
positions require. A close-out is the forced closing of an account's positions when its equity falls
below that level.

| Proof at 100,000 accounts | SP1 6.10.0 | RISC Zero 3.2.0 |
| --- | --- | --- |
| An order | 14.4 CPU-hours, taking 35 minutes | 76.7 CPU-hours, taking 2 hours 7 minutes |
| The close-out of an account with positions in every market | 38.8 CPU-hours, taking 1 hour 31 minutes | About 260 CPU-hours and about 7 hours, estimated at 3.4 times its largest proof |
| Size of the proof | 1,272,705 bytes | 222,668 bytes |
| Gas to verify the proof on chain, estimated | 1.84 billion, in 58 transactions | 272 to 548 million, in 9 to 18 transactions |

The study's rule picks the zkVM that needs fewer CPU-hours per step on the same host, or SP1 if the
two are close. SP1 needs 5.3 to 6.7 times fewer CPU-hours, so the rule picks SP1. RISC Zero's proof
of the close-out would take about 7 hours, past the 6-hour budget that a dispute allows for a proof.
SP1 pays for its speed on chain instead. Its proof is 5.7 times the size, and checking it costs more
gas.

**The step does not yet prove a command's full effect on the state.** The step checks each entry
that the witness gives against the state root. Nothing shows that the witness gives every holder,
order, account entry or market that the command reads. A witness can leave out an entry that changes
the result, and the step then proves a false post-state root. Making the witness complete needs a
decision between [four options](#options-for-a-complete-witness).

**Commands that process every account must first be split.** Some commands process every holder of a
market, or every account. Examples are the daily rollover, which charges overnight financing on
every position, and the close of each 10-minute reward period, which shares out MONKEY rewards. The
engine and its benchmark call a reward period an emission period. Each such command costs about 0.9
million SP1 cycles for every account it processes.

In a crash, the close-outs in a single price update can also read thousands of accounts. Each
command of either kind must first be limited to a few hundred or a few thousand accounts.

**Checking a proof on chain takes many transactions.** Both zkVMs normally wrap their proof in a
pairing wrapper, a small elliptic-curve proof that a contract can check cheaply. The dispute's
design rules out that wrapper, so a contract must check each proof directly.

An Arbitrum transaction may use at most 32 million gas, and neither zkVM's proof can be checked
within one. Both gas estimates are built up from measured parts. Almost all of the gas goes on
Poseidon2, the hash function that both proofs use.

**A dispute holds some withdrawals for about a day.** A checkpoint is a state root that the trading
server posts on chain, and withdrawals are paid against it. A dispute holds the checkpoint it
challenges and every later one until it ends, and the study calls that time the hold. Withdrawals
proven against an older checkpoint stay payable.

The figures that follow assume SP1, and that the entries every command reads are limited. Under
those assumptions, a dispute ends about 19 to 25 hours after its checkpoint is posted.

While a checkpoint is younger than a day, withdrawals and distribution claims against it share a
cap. At launch, the cap is a tenth of the vault's USDC in any 24 hours. The cap stops applying once
the checkpoint is a day old. A dispute ends close to that one-day mark, and in the worst case after
it.

## Recommendation

These six recommendations are for building the replay dispute, which waits on this study.

### 1. Decide how the step's witness is made complete

As built, the step proves the effect of a command on the entries it is given. A dishonest party
could therefore prove a false root by leaving out an account, an order, one of an account's own
entries, or a market.

The study recommends option 4, which
[Option 4: a witness from each side](#option-4-a-witness-from-each-side) describes in full. Each
side submits a list of the addresses it says the command reads, and the step proves the union of the
two lists. The union is closed over each account's family, which is the account's owner and the
owner's sub-accounts.

Option 4 needs one protocol version, which commits the counts, indexes and lookups that
[Option 4: a witness from each side](#option-4-a-witness-from-each-side) lists. Option 4 keeps
today's account leaf, which holds each account's balance and one count of its positions and binary
holdings.
It also keeps today's indexes and the vault's exit verifier.

The vault is the contract that holds the clients' USDC. If the trading server stops, the vault's
exit pays each account from a posted checkpoint. The exit verifier is the contract that checks each
account's claim in an exit.

A step then does the work of the pruned witness, which holds only the accounts that a command
changes or names. It also does the work of up to 2N listed addresses, where N is the most addresses
that each side may list.

A step also proves the presence or absence of each entry that it derives from the listed addresses
and the committed market ids. Those entries include each market's markout spreads, which every
command reads.

A markout is the move of the index price after a client's trade, in the trade's favour, in basis
points. One basis point is one hundredth of one percent. A market's markout spreads are the spread
history against which clients' markouts are scored.

A leaf kind is the type of entry that a leaf belongs to, such as an account, a position or a market.
The classification of leaf kinds behind option 4's list is a hand audit, not a proof that it is
complete. The build must classify each leaf kind in `crates/core/src/merkle/` by how commands read
it, and the step must require each derived key's leaf to be given or proven absent.

A test that only requires each leaf kind to have a class is not enough. Such a test fails on a new
kind, but it cannot fail on a command that reads a classified kind in a way that the kind's class
does not allow. The build therefore needs a read-mode test and an omission test, which
[Checking the classification](#checking-the-classification) describes. Those two tests, not this
list, decide what the root commits.

On the SEV-SNP host, the costliest ordinary command measured proves in SP1 in 1.5 hours when no
extra addresses are listed (N = 0). N is chosen from the 4.5 hours left of the budget, which is room
for about 300 more addresses. SP1's cost line is the straight line through the CPU-hours of SP1's
two measured proofs. The figure of 300 addresses is an extrapolation of that line to 4.3 times SP1's
largest proof.

Option 4's soundness rests on one property. Every genuine superset of the addresses that a command
reads, closed under families, must give the same result. The build must argue the property for every
command kind, and keep a differential test for each.

That differential test checks two things. The union of a pruned witness with random genuine accounts
and their families must give the same root. A listed sub-account without its owner must be rejected.
A further test checks that a witness missing one of an account's or a market's entries is rejected.

Option 4 also needs the addresses that every command reads limited to N. That includes price updates
and activations. An activation is the command that moves the log to a new protocol version.
[Recommendation 3](#3-limit-what-each-command-reads-first) covers that limit.

A derived set is a set that the engine rebuilds from the state, such as the holders of a market, and
that the state root does not commit. Option 2 commits every derived set to the state root, so a step
can check that a set is complete.

Option 2 gives the same proof size as option 4, on a guarantee that the state's structure gives
rather than the engine's code. It costs about 2.2 million more leaves, a protocol version for each
derived set, and about twenty times the work of computing the state root after the rollover.

Option 2 is the choice if a property of the engine's code is not an acceptable basis for a soundness
argument.

Options 1 and 3 do not work at 100,000 accounts. Option 1 is estimated at 311,000 CPU-hours a proof
in RISC Zero and 36,500 in SP1, from lines extended to about 4,060 and 1,060 times the largest
proofs.

Option 3 adds up to 19 hours to the hold. It also ties the dispute to RISC Zero's segment format,
the fixed-size pieces into which RISC Zero splits a run. The dispute would also depend on RISC
Zero's 3 GiB of guest memory. The 100,000-account state exhausted that memory under RISC Zero's
default allocator, which never frees memory.

### 2. Use SP1 6.10.0 for the step's proof

The rule picks the zkVM that needs fewer CPU-hours per step on the same host, or SP1 if the two are
close. Each zkVM was asked for its single proof of a whole run, which SP1 calls compressed and RISC
Zero calls succinct.

The figures below come from the SEV-SNP host. For an order at 100,000 accounts, SP1's compressed
proof took 14.4 CPU-hours and 35 minutes of wall time. For the close-out of an account with
positions in every market, it took 38.8 CPU-hours and 1 hour 31 minutes. For the order, RISC Zero
3.2.0's succinct proof took 76.7 CPU-hours and 2 hours 7 minutes.

RISC Zero's proof of the close-out is estimated at 260 CPU-hours and about 7 hours of wall time. The
estimate extends RISC Zero's line to 3.4 times RISC Zero's largest proof.

SP1 needs 5.3 to 6.7 times fewer CPU-hours, so the two are not close. The rule therefore picks SP1.
SP1 also has four further advantages:

- It runs the engine in 0.17 to 0.33 of RISC Zero's cycles, although the two zkVMs count cycles in
  different units. The saving comes from its 64-bit registers and its keccak syscall, a built-in
  circuit for the keccak hash.
- It claims 100 bits of security, with its query count chosen for the unique-decoding regime, whose
  security bound has a mathematical proof. RISC Zero claims 97 bits, which are conjectured.
- It gives the guest a 48-bit address space, against RISC Zero's 3 GiB.
- It fixed its latest soundness bugs in releases before the one measured.

SP1 costs more to verify. Its compressed proof is 1,272,705 bytes, against RISC Zero's 222,668. Its
direct verifier is estimated at 1.84 billion gas, or 58 transactions at Arbitrum's 32 million gas
each. RISC Zero's is estimated at 272 to 548 million gas, or 9 to 18 transactions
([recommendation 5](#5-verify-the-proof-directly-across-several-transactions)).

SP1's prover also held 26,707 to 28,295 MiB of memory at the settings used, against RISC Zero's
9,457 MiB. The host's 93 GiB holds either. RISC Zero 3.2.0 remains the alternative if the gas of
verification outweighs the CPU-hours of proving.

### 3. Limit what each command reads first

Each limit needs a protocol version of its own. The commands listed under
[Commands whose work grows with state](#commands-whose-work-grows-with-state) each walk a whole set.
A command walks a set when it processes every member, such as every account or every holder of a
market.

Each walk must be split across commands, so that each command reads only its slice. The state must
record, in entries that the state root commits, a cursor that marks how far the walk has reached and
a count of what is left.

The reward period's close comes first. It runs every ten minutes, over every account with a result
in the period. An account has a result when it realised a profit or loss, or when a debt of its was
written off or repaid in the period.

At the measured rates, a 6-hour proof carries about 390 accounts of these walks in SP1 on the
SEV-SNP host. On a machine of 64 cores, it would carry about 1,030, if the prover kept every core
busy. In RISC Zero it carries about 50 on the host and about
100 on 64 cores. These figures extrapolate SP1's line to 4.3 and 11 times its largest proof, and
RISC Zero's line to 2.8 and 5.0 times its own.

The settlement of binary options is already split, but it needs the cursor and the count too. Its
limit of 50,000 payouts a command is 5 to 14 times the 3,500 to 9,200 payouts that SP1 is estimated
to carry in the same budget. That estimate uses the benchmark book's 3.6 holdings per holder, and
the same extrapolation.

A price update's close-outs, fills and triggered orders must be limited as well. In a crash at
100,000 accounts, one price update reads about 24,000 accounts, by the line measured here. Deferring
the close-outs past the limit while the price keeps moving changes who absorbs the loss. That is a
risk decision of its own, separate from splitting the walks.

An activation may migrate a set of entries to a new form. An activation that migrates a set larger
than N splits its migration in the same way.

### 4. Make the witness binary

Most of a step's cost is in decoding the engine's JSON and re-encoding each leaf to check it. At
1,000 accounts, the command itself is only 4% of the step of the reward period's close. A witness of
leaves and paths in a fixed binary form, decoded once, would raise each of the limits above.

### 5. Verify the proof directly across several transactions

Put the hash function in contracts of its own, and split the check across several transactions. The
estimates, built from measured parts, are as follows:

- RISC Zero's succinct proof needs about 270 to 550 million gas, in 9 to 18 transactions.
- SP1's compressed proof needs about 1.84 billion gas, in 58 transactions, of which 20 million gas
  is calldata.

SP1's proof is 5.7 times the size, so its verifier is estimated at 3 to 7 times the gas.

### 6. Bind the deployment and the command prefix in the public statement

The public statement is what a proof makes public. It should name the deployment, that is, the chain
and the vault whose log the proof is about. It should also bind the step to the command prefix, a
running SHA-256 digest of every command in the log.

To do so, the guest hashes the command's log entry with SHA-256 and extends the prefix. It uses
SP1's SHA-256 syscall or RISC Zero's SHA-256 accelerator. The cost is about that of the hash of the
events, which the step already takes. That hash costs 2,000 to 35,000 SP1 cycles for a typical
command, and 740,000 for the close-out's 36 events.

## Results

Each zkVM counts cycles in its own unit. SP1 counts RISC-V instructions. RISC Zero counts user
cycles, and counts the cost of paging memory separately. Each zkVM's executor runs a guest and
counts its cycles without making a proof.

RISC Zero splits a run into segments, here of 2^20 cycles each, and pads each segment to a power of
two. Its proof covers the padded segments, which come to about 6% to 9% more than the user cycles
(`padded_cycles` in the executions). Every data file named in this section, such as
`exec-a100k.jsonl`, is in `results/`.

A pruned witness holds only the accounts that a command changes or names. It is the witness a
dispute would carry if the state root showed that the witness was complete. Today's state root does
not show it, as
[What stops a witness leaving out a member](#what-stops-a-witness-leaving-out-a-member) explains.

### Cycles per command at 100,000 accounts

The table gives one command of each kind that a checkpoint interval holds, each with its pruned
witness (`exec-a100k.jsonl`). A checkpoint interval is the run of commands between two checkpoints.
The book is the launch book at 100,000 accounts, a synthetic book with the mix of accounts,
positions and orders expected at launch.

These counts are for the step as committed. That step takes each subtree that branches off a
witness's paths by the hashes of its two children, as
[What stops a witness leaving out a member](#what-stops-a-witness-leaving-out-a-member) explains.
Taking subtrees in this way adds one keccak hash per subtree to each of the two roots, and 32 bytes
per subtree to the witness.

The 1,000- and 4,000-account books were measured on an earlier commit, and so were the mass events,
the cases of `crates/core/tests/mass_events_benchmark.rs`. Both were measured with an earlier step,
as [Method](#method) states. That earlier step costs 1.6 to 5.7 million fewer SP1 cycles per command
than the committed step. It costs 19 to 61 million fewer RISC Zero cycles. Both differences are over
the ten commands that both runs executed at 100,000 accounts.

The earlier step's 100,000-account executions, witnesses and cycles are kept as
`exec-a100k-v109.jsonl`, `witnesses-a100k-v109.jsonl` and `cycles-v109.csv`.

| Command | Events | Witness | SP1 cycles, keccak on its syscall | Of which the transition | RISC Zero cycles, keccak in software | RISC Zero segments of 2^20 cycles |
| --- | --- | --- | --- | --- | --- | --- |
| Market order opening a position | 2 | 146 KB | 25.4M | 3.4M | 110.9M | 114 |
| Market order adding to an account in every market | 2 | 239 KB | 36.0M | 3.8M | 217.4M | 221 |
| Limit order that rests | 1 | 142 KB | 24.8M | 3.4M | 107.6M | 111 |
| Cancel | 1 | 142 KB | 23.2M | 1.7M | 102.1M | 105 |
| Deposit | 1 | 144 KB | 23.4M | 1.8M | 104.5M | 108 |
| Withdrawal | 3 | 144 KB | 24.8M | 3.2M | 108.8M | 112 |
| Price update at the current price, filling and closing out nothing | 0 | 139 KB | 21.5M | 0.4M | 94.0M | 97 |
| Price update closing out an account in every market | 36 | 237 KB | 86.1M | 53.3M | 370.1M | 386 |
| Signed admin command (benchmark rates) | 22 | 146 KB | 43.2M | 22.2M | 129.8M | 133 |
| Tick with nothing due | 0 | 137 KB | 21.3M | 0.4M | 92.0M | 95 |

The transition is the work of applying the command itself. A resting order is an accepted order that
waits to be executed, such as a limit or stop order. A tick is the timer command, `Tick`, that makes
time-based events fall due.

A step whose witness holds one or two accounts costs 20 to 22 million SP1 cycles before the command
does any work. That fixed cost has four parts:

- decoding the engine's JSON for the state outside the accounts, 7.0 million cycles;
- re-encoding and checking each leaf given, 4.8 million;
- writing the leaves that every root writes and those the command changes, 4.7 million;
- computing the two roots, 3.2 to 3.7 million.

For an account with positions in every market, the fixed cost is 32 to 33 million cycles.

The transition is 0.4 million cycles for a price update at the market's current price, which fills
and closes out nothing. It is 1.7 to 3.8 million for a signed request, which includes recovering its
secp256k1 signature. It is 22.2 million for the signed admin command, with its ECDSA and ML-DSA-65
signature checks, and 53 million to close out an account with positions in every market.

On the earlier step, the same commands at 1,000 accounts cost about 1 million cycles less in SP1,
and 9 million less in RISC Zero, than at 100,000 accounts. These are `exec-a1k.jsonl` against
`exec-a100k-v109.jsonl`. The Merkle paths at 100,000 accounts are seven levels longer, and those
extra levels cost more in RISC Zero, where keccak runs in software.

SP1's keccak syscall, a built-in circuit for keccak, halves a typical step. A cancel at 1,000
accounts takes 38.4 million cycles with keccak in software, and 20.3 million on the syscall
(`exec-sp1.jsonl`).

A checkpoint interval at launch flow holds about 100,000 commands over about 19 minutes. That rate
is the 87 commands a second that `ops/runbooks/sev-snp-host.md` projects. About three quarters of
the commands are price updates, and a quarter are trading commands. The runbook's ten-times flow has
ten times the trading commands and three times the commands in all.

Every ten minutes, an interval also holds a reward period's close. Once a day, one interval also
holds the rollover and the close of the staking period, the period at whose end stakers are paid.
These are the costliest commands that an interval holds, as
[Commands whose work grows with state](#commands-whose-work-grows-with-state) shows.

The rollover at 100,000 accounts charges every position. Its pruned witness therefore holds all but
four of the accounts, which is 414 MB. It was executed with the earlier step on an Apple M5 Pro,
with 15 cores and 24 GB of memory, under a memory cap of 8,000 MiB.

SP1's executor passed the cap at 9,158 MiB and was stopped. RISC Zero's guest ran out of its 3 GiB
of memory after 35 minutes. That run used RISC Zero's default allocator, which never frees memory.
RISC Zero's reclaiming allocator, which costs extra cycles, was not tried.

### The whole state

A full witness holds the whole state. It costs about 0.91 million SP1 cycles and 4.5 million RISC
Zero cycles per account, and almost all of that is checking the witness.

At 1,000 accounts, a cancel's full witness takes 901 million SP1 cycles (`exec-a1k.jsonl`,
`exec-a4k.jsonl`). Most of those cycles go to these four parts:

- re-encoding and hashing the leaves, 517 million;
- decoding the JSON, 216 million;
- rebuilding the indexes, 110 million;
- applying the command, 1.7 million.

| Book | SP1 cycles, keccak on its syscall | RISC Zero cycles, keccak in software |
| --- | --- | --- |
| 1,000 accounts, 11 commands | 0.90 to 0.96 billion | 4.58 to 4.80 billion |
| 4,000 accounts | 3.64 to 3.90 billion | 18.05 billion (a cancel and a price update at the current price) |
| Each account | 0.91 million | 4.48 million |
| 100,000 accounts, by the line through them | About 91 billion | About 450 billion |

With the whole state, every command costs about the same, since checking the state is nearly all of
the work.

### Proving time and memory on CPUs

The proofs ran on the CPU alone, one at a time, on the SEV-SNP test host. A staging copy of the
trading server, in a confidential virtual machine of its own, ran beside the proofs (`host-snp.txt`,
`proofs-snp-host.jsonl`, `analysis/proving.py`). The host has:

- an AMD EPYC 8224P, with 24 cores and 48 hardware threads;
- 93 GiB of memory;
- Ubuntu 26.04.

The host's load average was 1.8 at the survey before any work began (`host-snp.txt`). Each run's
one-minute load average at its start still includes the threads of the work before it, which was a
build or the previous proof.

The SP1 runs set one worker of each kind and small buffers, as [Re-running](#re-running) shows.
SP1's default settings passed a memory cap of 56,000 MiB on the order after 92 seconds. A run with
two core workers and two recursion prover workers passed the cap after 127 seconds.

CPU time is the user and system time of every thread, with each of the 48 hardware threads counted
as a core. The last row of the table is a loop guest, a small program that runs a loop for a given
number of rounds.

| zkVM and proof | Program and input | Cycles | Wall time | CPU time | Peak memory | Proof |
| --- | --- | --- | --- | --- | --- | --- |
| SP1 6.10.0, compressed | The step, an order at 100,000 accounts | 25.4M | 34.6 min | 14.4 h | 26,707 MiB | 1,272,705 bytes |
| SP1 6.10.0, compressed | The step, the close-out of an account with positions in every market | 86.1M | 1 h 31 min | 38.8 h | 28,295 MiB | 1,272,705 bytes |
| RISC Zero 3.2.0, succinct, segments of 2^20 cycles | The step, an order at 100,000 accounts | 110.9M (119.5M padded, 114 segments) | 2 h 07 min | 76.7 h | 9,457 MiB | 222,668 bytes |
| RISC Zero 3.2.0, succinct, segments of 2^20 cycles | `guests/risc0-loop`, 100,000 rounds | 3.70M (4.19M padded, 4 segments) | 4 min 22 s | 2.6 h | 9,388 MiB | 222,668 bytes |

RISC Zero calls its proof a receipt. This page writes "proof" for it, and keeps "receipt" for the
record of a vault deposit. RISC Zero's proof of the close-out was not made. From the two RISC Zero
runs, it is estimated at about 260 CPU-hours and about 7 hours of wall time on this host. That is
past the dispute's 6-hour budget for a proof, and past the few hours this study allowed for one.

SP1's proof is 1,272,705 bytes for both the order and the close-out. For a loop guest of 20,000
rounds it is 1,272,601 bytes, 104 bytes fewer. The size of SP1's proof therefore depends on the
program only through its public values, the values that the proof makes public.

For each zkVM, the study fits a straight line through its two proofs. The line gives CPU time as an
intercept plus a cost per million cycles.

| | SP1 6.10.0, compressed | RISC Zero 3.2.0, succinct |
| --- | --- | --- |
| CPU-hours for the order step | 14.4 | 76.7 |
| Cycles per CPU-second, order step | 489 | 433 padded (402 user) |
| CPU time as a line through the two proofs of each, estimated | 4.2 h + 0.40 h a million cycles | 0 h + 0.64 h a million padded cycles |
| Hardware threads busy on average | 25 | 36 |
| Peak memory | 26,707 to 28,295 MiB | 9,457 MiB |

SP1's line has an intercept of 4.2 CPU-hours, which is not a fixed cost. A loop guest of 20,000
rounds took only 0.6 CPU-hours, at one core worker and one recursion prover worker with the other
settings at their defaults. That loop is about 0.3 million cycles, scaled from the 1.6 million of
100,000 rounds.

SP1's cost is therefore not linear from zero, and its line is fitted between the two steps, not
below them. RISC Zero's cost is in line with its padded cycles from 4 to 120 million.

On the same host and the same step, SP1 needs 5.3 times fewer CPU-hours for the order. It needs 6.7
times fewer for the close-out, where RISC Zero's figure is estimated. SP1 also takes 3.7 times less
wall time for the order, while keeping fewer hardware threads busy.

`proofs.jsonl` holds the measurement of a proof of RISC Zero 3.1.0's loop guest on an Apple M5 Pro,
at segments of 2^18 cycles. That prover proved 816 padded cycles per CPU-second, 1.9 times this
host's 433 at segments of 2^20 cycles. The study did not isolate the cause among the segment size,
the cores and the circuits. The host has two hardware threads for each of its 24 physical cores.

The table below estimates a proof of every command measured at 100,000 accounts, from the two lines.
The host columns divide CPU time by the hardware threads that each prover kept busy. The 64-core
columns divide it by 64. That assumes a core there does the work of a hardware thread here, and that
the prover keeps every core busy. Neither assumption was measured.

Each line passes through only two points, so its estimates carry the uncertainty of a two-point fit.
The rows outside those points are extrapolations. SP1's tick lies below its 25.4M-cycle point. RISC
Zero's rows above its 119.5M-cycle point reach 3.4 times it. The whole-state rows lie about 1,060
times beyond SP1's 86.1M-cycle point and about 4,060 times beyond RISC Zero's.

| Step | SP1 cycles | SP1 CPU-hours | SP1, this host | SP1, 64 cores | RISC Zero padded cycles | RISC Zero CPU-hours | RISC Zero, this host | RISC Zero, 64 cores |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A tick with nothing due | 21.3M | 12.8 | 30 min | 12 min | 99.6M | 63.9 | 1.8 h | 1.0 h |
| A typical command (an order), measured | 25.4M | 14.4 | 35 min, measured | 14 min | 119.5M | 76.7 | 2.1 h, measured | 1.2 h |
| An order adding to an account in every market | 36.0M | 18.7 | 44 min | 18 min | 231.2M | 148.3 | 4.1 h | 2.3 h |
| The signed admin command | 43.2M | 21.6 | 51 min | 20 min | 139.5M | 89.5 | 2.5 h | 1.4 h |
| The costliest ordinary command measured (the close-out of an account with positions in every market) | 86.1M | 38.8 | 1.5 h, measured | 36 min | 404.8M | 259.7 | 7.2 h | 4.1 h |
| The whole state at 100,000 accounts, extrapolated (1,060 and 4,060 times the largest proofs) | About 91 billion | About 36,500 | About 1,440 h | About 570 h | About 485 billion | About 311,000 | About 8,570 h | About 4,860 h |

### Commands whose work grows with state

Most mass events walk a whole set, such as every holder of a market, every account with a result in
the reward period, or every staker. Under any option, such a command carries every
member of the set in its witness, so its proof grows with the book. The protocol activation, the
second `Tick` of a binary settlement and the change of stress level walk no set.

The table covers the mass-event cases of `crates/core/tests/mass_events_benchmark.rs` and the
rollover, at 1,000 and 4,000 accounts. Each case uses the smallest witness that reproduces the
captured post-state root. A holders witness is the pruned witness plus every account that holds a
position, an order or a binary option in the market that the command prices. For a `Tick`, it adds
the holders in every market.

The column at 100,000 accounts extends the line through the two books, assuming that the accounts
walked keep their share of the book (`analysis/mass.py`). That column is in SP1 cycles.

The house is the account that takes the other side of every client trade. The senior notes are loans
of USDC to the house. Each note earns a coupon at the end of each staking period.

| Case | Witness | Accounts given, 1,000 / 4,000 | Events at 4,000 | SP1 at 1,000 | SP1 at 4,000 | SP1 per account | SP1 at 100,000 | RISC Zero at 1,000 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Protocol activation | pruned | 0 / 0 | 1 | 19M | 19M |  |  | 65M |
| Binary settlement, first `Tick` | pruned | 1,001 / 4,001 | 17 | 328M | 1,454M | 0.38M | 37B | 1,508M |
| Binary settlement, second `Tick` | pruned | 0 / 0 | 0 | 8M | 8M |  |  | 37M |
| Crash closing out 20% | pruned | 244 / 977 | 6633 | 895M | 3,649M | 3.76M | 92B | 4,061M |
| Crash closing out 50% | pruned | 421 / 1,691 | 8391 | 1,172M | 4,715M | 2.79M | 117B | 5,087M |
| Dividend capture | holders | 1,000 / 4,000 | 7 | 853M | 3,449M | 0.87M | 87B | 4,374M |
| Dividend ex-date open | pruned | 552 / 2,186 | 2214 | 611M | 2,447M | 1.12M | 62B | 3,471M |
| Reward period close | pruned | 999 / 3,999 | 4000 | 954M | 3,900M | 0.98M | 98B | 4,779M |
| Senior notes accrual | holders | 1,000 / 4,000 | 1 | 943M | 3,846M | 0.97M | 97B | 4,845M |
| Notes accrual after a gap, 1st command | holders | 1,000 / 4,000 | 7 | 1,011M | 4,103M | 1.03M | 103B | 4,984M |
| Notes accrual after a gap, 2nd command | holders | 1,000 / 4,000 | 5 | 995M | 4,093M | 1.03M | 103B | 4,960M |
| Notes accrual after a gap, 3rd command | holders | 1,000 / 4,000 | 2 | 961M | 3,934M | 0.99M | 99B | 4,885M |
| Split capture | holders | 1,000 / 4,000 | 7 | 853M | 3,448M | 0.87M | 87B | 4,372M |
| Split ex-date open | pruned | 552 / 2,186 | 29 | 733M | 2,865M | 1.30M | 72B | 3,860M |
| Staking period close | holders | 1,000 / 4,000 | 401 | 877M | 3,546M | 0.89M | 89B | 4,505M |
| Stress level 0 to 2 | pruned | 0 / 0 | 35 | 19M | 19M |  |  | 65M |
| Weekend gap start, none below margin | pruned | 1,000 / 4,000 | 16 | 929M | 3,786M | 0.95M | 95B | 4,672M |
| Weekend gap start, 20% below margin | pruned | 1,000 / 4,000 | 376 | 959M | 3,903M | 0.98M | 98B | 4,774M |
| Daily rollover | pruned | 996 / 3,996 | 12 | 918M | 3,738M | 0.94M | 94B | 4,650M |

Every walk costs 0.4 to 3.8 million SP1 cycles for each account it carries, which comes to 37 to 117
billion SP1 cycles at 100,000 accounts. A crash costs more per account, because each close-out is
executed as a trade.

The protocol activation and the change of stress level touch only market state and the derived
indexes here. The stress level widens spreads when markets move fast. Both commands cost what an
ordinary command does.

At the rates measured here (`analysis/proving.py`), a 6-hour proof on this host carries about 390
accounts of these walks in SP1, at 0.9 million cycles each. In RISC Zero it carries about 50, at 4.5
million cycles each. On 64 cores, the figures are about 1,030 and 100.

All four figures extrapolate the lines through the measured proofs. SP1's line is extended to
4.3 times its largest proof (86.1 million cycles) on this host, and to 11 times on 64 cores.
RISC Zero's line is extended to 2.8 and 5.0 times its largest proof (119.5 million padded cycles).

A payout of a binary option settles one holding, and the benchmark's book holds 3.6 holdings per
holder. A payout therefore costs about 0.10 million SP1 cycles and 0.40 million RISC Zero cycles.
The same budget carries about 3,500 payouts in SP1 and 560 in RISC Zero on this host. On 64 cores,
it carries about 9,200 and 1,200.

Each walk must first be split, so that no command processes more accounts than a proof can carry.
Each split is a protocol version. Splitting the work is not enough on its own. Each command of a
split walk must also read only its slice, so the state must carry a committed cursor and a committed
count of what is left.

The settlement of binary options is split at `MAX_BINARY_PAYOUTS_PER_COMMAND`, 50,000 payouts a
command. That limit is 5 to 90 times the payouts that these rates carry. Each command takes its
slice from a list of each strike's holders that the engine rebuilds from the accounts and that the
state root does not commit. It counts the holders left from that list. A command therefore still
reads every unpaid holder.

The senior notes' accrual is limited by `MAX_NOTE_EPOCHS_PER_COMMAND`, four staking periods a
command, but each staking period still walks every holder. Both splits need the cursor and the
count.

The dividend and split captures record each holder's position before a corporate action. On a
`Tick`, the holders witness of a capture carries the holders of every market, and so does that of
the staking period's close. That is more accounts than the command reads. The rows of the dividend
capture, the split capture and the staking period's close therefore overstate what a witness of only
the accounts that the command reads would cost.

### What stops a witness leaving out a member

The step checks that every leaf of every entry it is given is a leaf of the parent root. A witness
therefore cannot carry a false entry. However, the step cannot tell that an entry is missing.

The state root commits each entry. It does not commit the sets that a command walks, nor which of an
account's own entries exist. The root therefore cannot show that a witness holds the whole of these
four kinds of information:

- **Derived indexes.** All of these are rebuilt from the accounts, and left out of every leaf:
  - each market's holders, and its trigger book, which arranges the market's resting orders by the
    price at which each could first fill or trigger (`hot_indexes/`);
  - the take-profit, stop-loss and trailing-stop books, and each owner's sub-accounts
    (`hot_indexes/`);
  - the close-out index's keys (`closeout_index/`);
  - each market's resting-order index and binary holders (`MarketState::resting`,
    `MarketState::binary_holders`).
- **An account's resting orders.** Each order is a leaf keyed by its order id alone. The account's
  leaf counts its positions and binary holdings (`AccountLeaf::open_positions`), but not its orders.
- **An account's other entries.** Its volume book, which records the trading volume that sets its
  tier, is a leaf keyed by its address. So are its session keys, request nonce, toxicity score,
  stake, MONKEY reward and distribution entries, and the rest. The step checks them only when the
  witness gives them. A witness can give an account without its volume book, and the step then
  computes as if the account had none.
- **The sets outside the accounts.** Each market is a leaf keyed by its id, and no leaf lists the
  markets, although `Engine::house_nav` and the house's exposure sum over every one. Each market's
  markout spreads are a leaf of their own, keyed by the market's id, which every command reads. No
  leaf lists the sets that a command walks, scans or tests for emptiness either.
  [Option 4's description](#leaf-kinds-outside-the-addresses) classifies the leaf kinds.

A witness that leaves out a market where clients hold unrealised profit or loss changes the house's
net asset value (NAV). Every exposure cap reads that NAV. So does the house-loss trigger, which
raises the stress level when the house's loss over the last day passes a threshold.

A price update that should close out an account, fill an order or fire a stop does none of these
when the witness leaves out that account or order. The step then proves the post-state root of the
entries it was given.

The captures show this. A witness of the accounts that a command changes or names passes every check
of the step. Yet for the dividend's capture, the split's capture and the staking period's close, it
gives a different post-state root. Those commands read accounts that they leave unchanged.

The senior notes' accrual rejected that witness, but only because the witness kept the notes'
holdings while leaving out the holders' accounts. The holdings' leaves name those accounts. A
witness that leaves out both is not caught.

The step does catch a gap where the root commits an aggregate that the step recomputes. The exit
terms are a leaf that commits what the vault checks when it pays out an exit. They hold totals over
every pending and held deposit, and those totals fail to match when a witness leaves out a deposit.

The dispute's statement binds the command's events to the log's prefix. That binding caught every
omission captured here, because each omission changed the events. For example, the pruned witness of
the staking period's close emits 1 event instead of 101, and the dividend capture's event counts the
holders it captured.

The binding does not catch an omission that changes only the state. A market order filled for an
account that the witness gives without its volume book is one such case.

Even the full witness is complete only if the step also checks the reverse direction. Every leaf in
the witness's part of the tree must be a leaf of an entry given. The step checks only that every
leaf given is in the part.

The part must also show what each subtree off the paths holds. Otherwise a witness could pass off a
lone leaf as a subtree, given only by its hash. Removing that leaf's sibling would then leave the
leaf where it is, instead of lifting it up the tree, and give a false root.

The step therefore takes each such subtree by the hashes of its two children, hashed as a node. No
leaf's hash can match a node's, because the two are domain-separated (`step/src/trie.rs`, with a
test). The 100,000-account cycles and proofs include that check. The 1,000- and 4,000-account books
and the mass events were measured before it, as
[Cycles per command at 100,000 accounts](#cycles-per-command-at-100000-accounts) says.

### Options for a complete witness

Four options would make the witness complete. The table compares them, and the sections after it
give each option's costs. N is the most addresses that each side may list under option 4.

| Option | Protocol change | A step's proof at 100,000 accounts |
| --- | --- | --- |
| 1. The whole state in one proof | None | About 91 billion SP1 cycles or 450 billion RISC Zero cycles |
| 2. Commit the derived sets to the root in key order, so that a witness proves a range complete | A protocol version for each set | The pruned witness's 21 to 86 million SP1 cycles, plus two paths per range |
| 3. Bisect into the zkVM's execution, down to one segment | None | One segment of 2^20 cycles, about 40 CPU-minutes at the rate above |
| 4. A witness from each side, whose union the step proves | One protocol version | The pruned witness, plus up to 2N addresses at about 0.9 million SP1 cycles each, plus a path for each entry proved present or absent |

#### Option 1: the whole state in one proof

Option 1 needs no protocol change. Executing the whole state at 100,000 accounts passed the 8,000
MiB cap in SP1's executor. It also ran RISC Zero's guest out of memory under its default allocator.
Proving it is estimated at 311,000 CPU-hours in RISC Zero and 36,500 in SP1, from lines extended to
about 4,060 and 1,060 times the largest proofs.

#### Option 2: commit the derived sets in key order

Option 2 commits the derived sets to the state root in key order, so that a witness can prove a
range of keys complete. Each set needs a protocol version of its own. The sets are these:

- the close-out keys;
- the indexes of triggered orders, take-profit and stop-loss levels and trailing stops, each kept by
  the price that reaches them;
- the holders and the binary holders;
- each owner's sub-accounts and each account's orders;
- the market ids, and the other sets that a command walks.

The books hold 4.5 positions and 8.2 to 8.6 resting orders per account (`book-counts.txt`). At those
rates, a 100,000-account book's sets add about 2.2 million leaves to today's 2.59 million. The new
leaves are the two ends of each position's close-out key, a holder per position, and a trigger per
order.

The rollover re-keys every position. Moving a key in key order removes its old leaf and writes a new
one. The rollover therefore makes about 1.8 million leaf writes beside its 100,000. Its root work
grows from 0.78 seconds to about 15 seconds, twenty times as much, at the 7.8 µs per leaf measured
here.

That measurement is `root_work_100k.txt`, from `tests/commands.rs` at 100,000 accounts. It ran
without `CAPTURE_DIR`, because a capture computes the post-state root itself. Under option 2, the
close-out index's keying rules also become part of the protocol. So do its keying allowance, the
number of positions the index may key in one command, and the queue of accounts still to key.

#### Option 3: bisect into the zkVM's execution

RISC Zero proves each segment from a Merkle root of the guest's memory to the next. The dispute
could therefore narrow a disagreement over the full-state step down to one segment. Option 3 needs
no protocol change, and its final proof covers one segment of 2^20 cycles, about 40 CPU-minutes.

Each side must first execute the full-state guest, which is about 450 billion RISC Zero cycles. That
takes about 64 minutes at the 118 million cycles a second at which its executor ran here. The
dispute then needs about 19 more halvings, which is up to 19 more hours. A halving takes two moves,
and each move may take up to 30 minutes.

Option 3 needs RISC Zero 3.2.0 or later. The state must also fit RISC Zero's 3 GiB of guest memory,
which the 100,000-account state overflowed with the default allocator.

#### Option 4: a witness from each side

Under option 4, each side posts the addresses that it says the command reads, at most N of them,
with their families. The step proves the union of the two lists.

Several entries below record custody of the vault's deposits. A deposit receipt records a vault
deposit as the trading server saw it on chain, and a deposit's principal is the amount deposited.
The finalised frontier is the point below which those deposits are final.

A terminal hold keeps a deposit's principal out of an account's cash for good. A credited reference
names a deposit already credited, and a legacy one was credited without a block or finality proof. A
legacy principal is the amount of such a credit, awaiting a receipt.

Option 4 needs one protocol version, which adds the following:

- a leaf of its own for each account, keyed by the account's address, counting its resting orders.
  The account leaf stays unchanged, and so does the vault's exit verifier, which reads it;
- the market ids, and a count of each set that a command walks, including the head and tail of the
  senior notes' redemption queue;
- a count or a flag for each set outside the addresses that a command tests for emptiness;
- for the scans, a count of the legacy credited references, and the legacy principals in an ordered
  range or counted by transaction;
- the custody receipts' indexes, which are these:
  - the live receipts above the finalised frontier, by deposit id, with the missing-id runs and
    their principals. A missing-id run is a run of deposit ids that no live receipt holds;
  - the terminal holds;
  - the unfinalised receipts, in block order;
- for the bug bounty awards, a lookup by advisory that ignores ASCII case, the next award id, and a
  queue of the awards still unpaid. Each award is approved for one security advisory.

The version also needs the read-mode test and the omission test that
[Checking the classification](#checking-the-classification) describes. Those two tests, not the
list above, decide what the root commits.

A step's proof does the work of the pruned witness, and of up to 2N addresses at about 0.9 million
SP1 cycles each. It also checks a path, proved present or absent, for each of these:

- each leaf kind keyed by each address, except that an address's withdrawal approvals are checked
  only at the keys that the command reads or creates;
- each leaf kind keyed by each committed market id, which are the market and its markout spreads;
- each leaf keyed by the key of an entry given;
- each key that the command looks up, and each committed count, flag or structure that it reads.

Option 4 adds one more move to the dispute. It also requires the addresses that every command reads
to be limited to N, whether the command is a walk, a price update or an activation.

On the SEV-SNP host, the costliest ordinary command measured proves in SP1 in 1.5 hours at N = 0.
That leaves about 4.5 hours, which is room for about 300 more addresses at 0.9 million cycles each,
so N is about 150 (estimated). N is chosen from the time left.

Option 4 is sound only on one condition. An address outside a family-closed superset of the
addresses that a command reads must never change the command's result. The sections below give the
argument for that condition, which is argued, not proven, as [Limits](#limits) says.

#### Deciding by the union

Under option 4, the honest side lists every address that the command reads, whether an account's or
a staker's. It finds those addresses by replaying the command natively. Adding genuine addresses to
that list does not change the step's result. The side whose claimed root equals the union's proven
root therefore wins.

The option needs every genuine superset of the addresses that a command reads, closed under
families, to give the same result. Whether an account is closed out, whether its orders are filled,
and whether its stops fire depend only on entries that the command reads. Those are the account's
own, its family's, and the committed market state.

The close-out index keys an account by a range of prices for each of its positions. Within those
ranges, the account stays at or above its close-out level. An account that the command does not read
is a keyed account whose ranges hold the command's price. The command therefore finds that account
safe and leaves it alone.

An account that the index has not keyed is valued again in full, so the command reads it. After a
crash, the accounts waiting to be keyed are therefore read, and must be listed.

The close-out index relies on the same property for close-outs, and its test oracle checks it. Fills
and triggered orders have no such check.

#### Families

The union must be closed under families. In protocol version V98 and later, as the
[version list](../../crates/core/src/protocol/versions.rs) describes, an account's volume tier
counts the volume books of its owner and of the owner's other sub-accounts. Under the same versions,
its toxicity add-on is its owner's. The toxicity add-on is the extra spread charged to accounts
whose trades tend to precede price moves in their favour.

An account's tier and add-on therefore depend on its family, and so does the closing price at which
its stops fire. Without the family, a dishonest side could list a genuine sub-account without its
owner. That would drop the sub-account to a lower tier, and fire a stop that the full state does not
fire.

For each listed account, the step therefore adds the account's owner. A sub-account's owner is the
account that its sub-account leaf names, and any other account is its own owner. The step also adds
each of the owner's sub-accounts, whose addresses derive from the sub-account factory contract at
indexes 0 to 9, each proven present or absent. Family members count toward N, so one listed account
can cost eleven.

#### Complete addresses

Each address in the union must also be complete. The step derives the key of each leaf kind keyed by
the address. It also derives, from the account's counted positions, the keys of each position's
levels and open time. A position's levels are its take-profit and stop-loss levels, and its open
time sets its profit fee. The step requires each of those leaves to be given or proven absent.

Only the account's orders need a count, because each is keyed by a global order id. The count is
kept in a leaf of its own, so the account leaf stays as it is. The account leaf holds the account's
balance and one count of its positions and binary holdings. The vault's exit verifier, the contract
that checks an account's claim in an exit, rehashes that leaf. The verifier therefore stays
unchanged too.

An account's withdrawal approvals, keyed by its address and a payout nonce, stay outside that rule.
A command only creates an approval at a fresh nonce, so the step authenticates only the approval
keys that a command reads or creates. It leaves the address's earlier approvals in subtrees that the
witness gives only as hashes. Otherwise an address added to a list would carry its whole withdrawal
history.

An address need not hold an account. A staker with no trading account is listed by its address in
the same way.

#### Complete markets

Each committed market id is complete in the same way. The step derives the keys of the market's leaf
and of its markout spreads, and requires each to be given or proven absent.

Scoring measures each markout in units of the market's markout spread. Every command reads the
spreads. The engine samples each market's index price on a grid of points 5 seconds apart. A market
has a tradeable index price when all three of these hold:

- the market is in session;
- no corporate action halts it;
- its quotes give an index price.

A market's spread history is open when the market had a tradeable index price at the last grid
point. At the next grid point, the change in the index price since the last one counts toward the
spread only if the history is still open.

The history closes before the next grid point when the market is left without a tradeable index
price. A quote that ages out, a price update or a relisting can each leave the market without one. A
relisting changes the terms of a market already listed.

The engine's `sample_markout_spreads` function runs at the start of every command and does one of
two walks. The first command after a grid point walks every market's spread history. Any later
command before the next grid point walks only the open histories, to look for quotes that have aged
out. A price update or a relisting that leaves its market without a tradeable index price closes
that market's history at once.

Scoring a markout that has come due divides it by its market's trailing spread, or by the market's
floor where the floor is higher. If a witness leaves out a market's spreads, the step starts that
market's spread history again, and scores the market's markouts against the floor. That moves
toxicity scores, and so the toxicity add-on in the closing price at which each stop fires, without
changing an event.

#### Sets keyed by an address

The union of the listed addresses also covers each set keyed by an address. Some commands walk such
a set and read every member, so the honest side lists them all. These commands are:

- the reward period's close, which walks each account's result in the period, write-offs included;
- the staking period's close, which walks the stakes;
- the last part of a carried genesis, which walks the entitlements and the stakes. A carried genesis
  is the start of a new log that carries state over from an earlier one;
- an activation, which walks the set it migrates, as the activation of protocol version V42 does for
  every session key and that of V98 for every sub-account link.

Other commands test such a set for emptiness. A carried genesis tests the accounts, entitlements,
stakes and distributions, and opening the senior notes tests the accounts.

Relisting a market tests whether any account holds a position in it. It does so before it changes
the market's quote currency or benchmark, tightens its price rules, adds a weekend gap within the
notice period, or adds a futures contract.

The result of each such test depends only on whether the set is empty. The honest side must
therefore list one member of each such set that is not empty, which the union then holds, and no
count is needed.

#### Leaf kinds outside the addresses

Outside the addresses, what the step needs depends on how a command reads each leaf kind, not on the
set. A reading by hand of the commands puts the leaf kinds of `crates/core/src/merkle/` in the
classes below. A kind read in several ways appears in each of its rows.

A hand reading can miss something that a command reads. The tests in
[Checking the classification](#checking-the-classification), not this table, decide what the step
needs.

| How commands read it | Leaf kinds | What the step needs |
| --- | --- | --- |
| Given whole | The leaf of the engine's other state, kind 0, which holds what no keyed leaf holds; the exit terms; the senior notes' market leaf, written at every root | The leaf, checked against the root |
| Keyed by an address | The account's own leaves, listed below the table | Each derived from each address in the union, given or proven absent. Positions and binary holdings are checked against the account leaf's count, and open times and levels are derived from them. Resting orders are checked against the new count leaf. |
| Keyed by a committed market id | Market; markout spreads | Each derived from each market id, given or proven absent |
| Keyed by the key of an entry given | A receipt's unfinalised credit; a pending or held deposit's record | Given or proven absent beside the entry |
| Looked up or created at a key that the command names or derives | Credited reference, staking reference, corporate reference, receipt, receipt index (by transaction), legacy principal, pending deposit, held deposit, request nonce under a session key's address; withdrawal approval, at the fresh payout nonce at which a command creates it | A path, present or absent, for that key alone |
| Tested for emptiness | Credited references, receipts, staking references, awards, legacy principals, pending deposits, held deposits; keyed by address, accounts, entitlements, stakes and distributions; and keyed by address and market, the positions in one market | A committed count or flag; for a set keyed by an address, one member listed by the honest side |
| Scanned | Credited references, for legacy ones; legacy principals, by transaction; receipts, through the indexes rebuilt from them; awards | A committed count of legacy credited references; the legacy principals in an ordered range, or a count per transaction; the receipts' indexes, committed; for awards, a lookup by advisory that ignores ASCII case, the next id and a queue of the unpaid awards |
| Walked | The walked sets, listed below the table | The set whole, against a committed count, or for the note redemptions against their queue's head and tail. For the root's bookkeeping alone, the deposits' totals can be carried forward from the exit terms, adjusted by the deposits that a command changes. A walk, including a migration, needs the deposits whole against a committed count, since leaving one out keeps the totals. A set keyed by an address needs every member listed by the honest side. |

The leaves keyed by an address are these:

- keyed by address alone:
  - the account;
  - the request nonce;
  - the entitlement;
  - the reward period result;
  - the distribution;
  - the stake;
  - the session keys;
  - the MONKEY reward ledger;
  - the toxicity score;
  - the volume book;
  - the eligibility;
  - the reversed deposits;
  - the sub-account link;
  - the note holding;
- keyed by address and market:
  - the position;
  - the binary holding;
  - the open time;
  - the levels;
- the resting order, which is keyed by its order id.

The walked sets are these:

- the markets and their markout spreads, complete through the market ids;
- the pending markouts;
- the withdrawal queue;
- the pending corporate actions;
- the note redemptions;
- the pending and held deposits. The exit terms total them at every root. The activation of protocol
  version V91 walks them to write each deposit's record leaf;
- the receipts. The activation of protocol version V26 reads every receipt to check its terminal
  holds. The activation of V77 walks the receipts that await finality, to write each one's
  unfinalised credit, and the held deposits, to rewrite each one's leaf. Each activation needs the
  receipts it reads whole, against a committed count;
- the staking references. The activation of protocol version V27 commits each staking reference as
  a leaf of its own, so it walks them all, and needs them whole against a committed count;
- keyed by address, these sets:
  - the accounts;
  - the reward period results;
  - the stakes;
  - the entitlements;
  - the session keys;
  - the sub-account links;
  - the note holdings.

  The reserve for reversals at a staking period's close reads every account. The activation of
  protocol version V22 sums every balance.

#### Retained history and scans

Several sets are retained history and only grow:

- the credited, staking and corporate references;
- the receipts and the receipt index;
- the withdrawal approvals.

The launch book alone holds 100,000 credited fund references, about 2 MB, so an ordinary command's
step must never need such a set whole. Only the activations among the walked sets need the receipts
or the staking references whole, split under N as
[Limiting what commands read](#limiting-what-commands-read) describes.

The legacy principals and the pending and held deposits also lose members, by adoption, screening
and reversal.

Several commands are rejected once a set is no longer empty:

- an unsigned operator command, once the credited references or the receipts are not empty;
- opening the senior notes, once the credited references or the accounts are not empty;
- a carried genesis, once any of these sets is not empty: the staking references, awards, credited
  references, receipts, pending deposits, held deposits, accounts, entitlements, stakes or
  distributions;
- the migration of legacy credits, once the legacy principals or the receipts are not empty;
- relisting a market with another quote currency or benchmark, tighter price rules, a weekend gap
  inside its notice or another futures contract, once an account holds a position in it.

The senior notes' redemption queue is read at its two ends. Its first ticket is the next to be paid.
A new request falls due after its own notice, and no earlier than the due date of the queue's last
ticket. A holding does not name its ticket, so the queue's head and tail are committed with the
queue.

The scans are these:

- **Awards.** Approving an award scans every award for the same advisory, compared without regard to
  ASCII case, and takes the next id from the set's length. Paying awards scans for those still owed.
  A lookup keyed on the exact advisory would accept a duplicate that the engine rejects, so the
  lookup is keyed on the advisory with its case folded.
- **The exit terms.** When the engine computes a state root, it writes the exit terms from indexes
  rebuilt from every retained receipt (`exit_deposit_frontier`). From those indexes, the engine
  derives the deposit cursor past the highest live deposit id, and the live receipts' principal. It
  also derives the missing-id runs below that cursor, with the last principal recorded at each.
- **Custody credits.** Custody credits read the same indexes, and the terminal holds by transaction.
  A frontier's advance reads the first unfinalised receipt in block order.
- **Custody finality.** Activating custody finality scans the credited references for legacy ones,
  and the legacy migration compares them with the credits it is given. A committed count of legacy
  credited references settles both.
- **Legacy principals.** Every custody credit whose reference is not itself a legacy one tests
  whether any legacy principal shares its receipt's transaction (`adopt_legacy_deposit`). That needs
  the legacy principals in an ordered range, or a count per transaction.

A reversed receipt above the frontier leaves its id's principal in the missing-id runs, although no
live receipt holds it. One receipt cannot rebuild any of the custody indexes, so they must be
committed, including the missing-id runs and their principals.

The alternative is to carry the exit terms' cursor, missing-id runs and live principal forward from
the pre-state's exit-terms leaf. A step may do so only when all of these hold:

- it changes no receipt;
- it moves no frontier;
- it changes no rule that derives those fields.

An activation that changes such a rule supplies the custody data instead. The activation of protocol
version V39 is one example. It changes which missing ids the unheld principal leaves out. The unheld
principal is the last recorded principal of the deposit ids below the cursor that no live receipt
holds. It leaves out the ids that the exit terms' list of missing ids names.

The live receipts grow with the receipts not yet final, and the terminal holds grow with the receipt
history retained.

Each count, flag, id or queue end is a small leaf of fixed size, written by the commands that change
it. The advisory lookup, the award queue, the legacy principals by transaction and the receipts'
indexes grow with what they hold. The step's cost for each is a path, or the walked set it already
carries.

#### Checking the classification

The classification in [Leaf kinds outside the addresses](#leaf-kinds-outside-the-addresses) is a
hand audit of the leaf kinds, and of what it found commands reading. It is not a proof that the
classification is complete. Such an audit can miss a way in which a command reads a kind that the
audit has already classified. A walk of a set, a test of a set for emptiness and a scan are
examples.

A test that only requires each leaf kind to have a class therefore catches too little. It fails on a
new kind with no class, but it passes a command that reads a classified kind in a way that the
kind's class does not allow. Option 4's build must instead check the classification against how
commands behave, in three parts:

- each leaf kind is classified by the ways in which commands read it;
- the step requires each derived key's leaf to be given or proven absent;
- a read-mode test and an omission test hold the commands to the classes.

The read-mode test records, through the state's tracked accessors, how each command reads each leaf
kind. Each accessor records how the command read the accessor's collection: by one key, by
iteration, by its length or whether it is empty, or by its first or last entry. A derived index,
such as the receipts awaiting finality, records nothing itself. Reading through one therefore counts
as an iteration of the leaf kind that it is built from.

The test runs the mass events and every reference log, which is the log committed for each protocol
version in `crates/core/tests/reference/`. It fails on any way of reading a kind that the kind's
class does not allow.

The omission test takes the sets that each command walks, scans or tests for emptiness from what the
read-mode test records, not from the table. It drops each member of each such set from the command's
witness, one member at a time. The step must refuse each such witness, or give the same root as the
full witness. The test works as `tests/root_coverage.rs` does, which changes each leaf of the
engine's encoding in turn and requires a different root.

Those two tests, not the table, decide what the root must commit.

#### Limiting what commands read

The state outside the accounts was 95 KB in every pruned witness here, at 1,000 to 100,000 accounts.
That is because the pruning drops each credited and staking reference that names no kept account.
The senior notes' witnesses, which keep every holding, came to 184 to 491 KB.

Either side may pad its list with genuine addresses, so a step does the work of the pruned witness
plus 2N addresses.

The addresses that every command reads must fit N, not only the walks, because the dishonest side
chooses which command to dispute. A price update that closes out accounts, fills orders or fires
stops across many accounts reads every one of those accounts. The crash closing out 20% read 977
accounts at 4,000, and would read about 24,000 at 100,000 by the line through them.

Limiting such a price update defers the close-outs past N to later commands while the price keeps
moving. That changes who absorbs the loss. It is therefore a change to the protocol's risk, separate
from the cursor splits of the walks.

An activation's migration walks the set it migrates. A set outside the addresses must be complete
against a committed count, not an aggregate over it. A set keyed by an address is complete through
the union of the two lists, since the honest side lists every member. A version that migrates a set
larger than N therefore splits its migration too.

### Building engine-core as a guest

`engine-core` builds for the targets of both zkVMs from this repository's source. The targets are
SP1's `riscv64im-succinct-zkvm-elf` and RISC Zero's `riscv32im-risc0-zkvm-elf`. Each guest builds
with its zkVM's own Rust toolchain (`scripts/build-guests.sh`), in about three minutes.

Both targets have `std`. `serde_json` and `alloy-primitives` therefore compile as they do for the
trading server. So do `k256`'s secp256k1 recovery for signed EIP-712 requests, and the `ml-dsa`
0.1.2 verifier for the operator's hybrid admin signatures.

The build sets what each zkVM's SDK sets. Atomics are lowered to plain loads and stores, a panic
aborts (`panic = abort`), and `getrandom` uses its custom backend, which the engine never calls. The
guest keeps the trading server's overflow checks. The guest ELFs are 9.6 MB for SP1 and 8.7 MB for
RISC Zero (`host-snp.txt`).

SP1 executed these witnesses, and each ran to completion:

- every witness of the 1,000- and 4,000-account interval books, and of the 1,000-account mass
  events;
- the 4,000-account mass events' witnesses in the table above;
- the 100,000-account pruned witnesses, except the rollover's.

RISC Zero executed every witness of the 1,000-account books, two full witnesses at 4,000 accounts,
and the same 100,000-account witnesses as SP1. Each ran to completion.

The host programs, the native programs that run a guest in its zkVM, record the first word of the
output, which is the parent root. Run natively, the same step gives the captured post-state root for
every witness except the pruned ones that
[What stops a witness leaving out a member](#what-stops-a-witness-leaving-out-a-member) names.

The one patch adds a module of functions that read out the leaf writes from which a root is
computed, as keys and value hashes. The patch changes no transition and no root. Only the step calls
the module's functions.

A precompile is a circuit built into a zkVM that proves a common operation far more cheaply than the
same work in ordinary instructions. This table gives the precompiles that each zkVM offers for what
the engine hashes and checks.

| Operation in the engine | SP1 6.10.0 | RISC Zero 3.2.0 | Used here |
| --- | --- | --- | --- |
| keccak-256 (the state tree, EIP-712 and events) | keccak-f syscall, through SP1's patch of `sha3` 0.10 | keccak circuit (`sys_keccak`), proved apart and joined as an assumption | SP1's, which halves a typical step |
| SHA-256 (the command prefix) | SHA-256 extend and compress syscalls, through SP1's patch of `sha2` | SHA-256 accelerator, through RISC Zero's patch of `sha2` | Not needed by the step as built |
| secp256k1 recovery (signed requests) | secp256k1 add, double and decompress syscalls, through SP1's patch of `k256` | 256-bit modular arithmetic (`bigint2`), through RISC Zero's patch of `k256` | Not tried, because the engine depends on `k256` 0.14 |
| ML-DSA-65 verification (admin commands) | None, though its SHAKE could use the keccak syscall | None | No, because `ml-dsa` 0.1.2 hashes with `sha3` 0.11, which SP1's patch does not cover |

### Verifying the proof on the EVM without a pairing wrapper

Both zkVMs make a STARK, a proof whose only cryptographic assumption is a hash function. Neither
zkVM ships a contract that checks its STARK directly. Both verify on the EVM through a pairing
wrapper, a Groth16 or PLONK proof over the BN254 curve, and the dispute's design rules that out.

A direct verifier rehashes every Merkle path and opened row in the proof, with the zkVM's own hash.
Both zkVMs hash with Poseidon2 over a 31-bit field, for which the EVM has no precompile. The gas of
each part was measured on solc 0.8.36 and the Cancun EVM (`gas/`).

| Operation | Gas |
| --- | --- |
| A Merkle node by keccak-256 / by SHA-256 (precompile) | 245 / 678 |
| A multiplication in BabyBear's degree-4 extension | 1,120 |
| A Poseidon2 permutation, width 16, in Solidity with memory arrays, simplified linear layer | 150,143 |
| A Poseidon2 permutation, width 16, looped in assembly, simplified linear layer (BabyBear / KoalaBear) | 92,767 / 110,448 |
| A Poseidon2 permutation fully unrolled in assembly with Plonky3's linear layers: BabyBear width 16, BabyBear width 24 (RISC Zero's), KoalaBear width 16 (SP1's) | 42,555; 76,606; 45,665 |

Each permutation is a stand-in with arbitrary round constants and diagonal. It measures gas, and it
is not a hash.

The unrolled permutations take Poseidon2's rounds and linear layers as Plonky3 builds them. An
external layer comes before the first round and after each full round, and the internal layer after
each partial round. The looped permutations use a cheaper linear layer, so they understate their
gas.

Unrolled, each permutation fills a contract of its own. The contract is 22,428 bytes for BabyBear at
width 16, and 24,352 bytes for KoalaBear. For BabyBear at width 24 it is 40,606 bytes, which is over
EIP-170's limit of 24,576 bytes on a contract's size.

Real round constants are wider than the stand-in's, so even the width-16 contracts come to the
limit. RISC Zero's permutation must be split across two contracts or looped, at a cost that the
estimate below leaves out.

Each proof has the same size for every program, apart from its public values. RISC Zero calls the
proof data inside its proof the seal. The table below uses "seal" for both zkVMs'
proof data. RISC Zero's proof is the same size for the loop guest and the step. SP1's proof for a
loop guest is 104 bytes smaller than for the order and the close-out.

The measured size is therefore the step's (`proofs-snp-host.jsonl`), and `analysis/gas.py` builds
the verifier's gas from it:

| Proof | Seal | Calldata | Poseidon2 permutations | Gas, unrolled hash | Transactions at Arbitrum's 32 million gas |
| --- | --- | --- | --- | --- | --- |
| RISC Zero 3.2.0 succinct | 222,668 bytes | 3.5 million gas | 3,479 to 6,958 | 272 to 548 million | 9 to 18 |
| SP1 6.10.0 compressed | 1,272,705 bytes (15,005 of them zero, counted on the order's proof, `proof_zero_bytes`) | 20.2 million gas | 39,772 | 1,839 to 1,848 million | 58 |

RISC Zero's calldata uses the 1,340 zero bytes counted in the 3.1.0 proof, and the 3.2.0 proof's
count may differ. Each 100 zero bytes more or fewer moves the calldata's cost by 1,200 gas.

A direct verifier of either proof does not fit in one Arbitrum transaction, so it splits the check.
One transaction draws the Fiat-Shamir challenges, the verifier's random choices derived from the
proof, and stores them. The other transactions each check a share of the queries' paths against
them.

SP1's compressed proof opens 124 queries to RISC Zero's 50, with a permutation at 60% of RISC Zero's
gas. It is also 5.7 times the size. Its verifier is therefore estimated at 3 to 7 times RISC Zero's
gas.

SP1's 1.27 MB of calldata alone costs more than 20 million gas, which no single transaction of 32
million gas can carry together with the check. The permutation count for SP1 assumes one permutation
per 32 bytes of the file, which includes the file's small header and the public values.

Arbitrum caps a block's execution gas at 32 million, so no transaction can use more. The price of
the calldata on the parent chain comes on top.

### Post-quantum security

Both proofs are STARKs whose only cryptographic assumption is the hash, Poseidon2 over a 31-bit
field, modelled as a random oracle. No discrete logarithm or pairing appears unless a SNARK wrapper
is added, which the design rules out. Shor's algorithm therefore breaks neither proof.

A quantum adversary could search the Fiat-Shamir transcript for a lucky set of queries, with
Grover's square-root speed-up. The known bound for such arguments in the quantum random oracle model
(Chiesa, Manohar and Spooner, 2019) loses up to half the bits of query soundness. Symmetric keys
lose the same factor.

| | SP1 6.10.0 compressed | RISC Zero 3.2.0 succinct |
| --- | --- | --- |
| Hash | Poseidon2 over KoalaBear, width 16 | Poseidon2 over BabyBear, width 24 |
| Commitment | Basefold over multilinear polynomials, rate 1/4 | FRI, rate 1/4, folding by 16 |
| Queries and grinding | 124 queries and 16 bits of proof of work | 50 queries, no grinding |
| Classical security claimed | 100 bits, with the query count chosen for the unique-decoding regime, which has a proof (`sp1-primitives`'s `fri_params`) | 97 bits, conjectured under the ethSTARK toy-problem conjecture, at segments of 2^20 cycles (`risc0_zkp::QUERIES`) |
| Query soundness against a quantum adversary, by the halving bound | About 50 bits | About 48 bits, conjectured |

The figures above are the query terms. Doubling the queries raises only those terms, at about twice
the proof size and verification gas.

Both systems also draw their algebraic challenges from a degree-4 extension of a 31-bit field, which
gives about 124 bits. The same halving leaves that near 62 bits, so more queries alone do not reach
100 bits against a quantum adversary. That would also need a larger extension field, and an analysis
of every term together, which this study did not do.

Both systems pin their query counts as constants in their crates. A change therefore means forking
the prover and its recursion circuits.

### Soundness record

Both zkVMs have had bugs that let a prover make a proof of a false statement. Each bug was fixed in
a release. The table comes from each project's GitHub security advisories.

| zkVM | Published | Severity | What a prover could do | Fixed in |
| --- | --- | --- | --- | --- |
| RISC Zero | 2026-12-15 | Critical | Forge composite, succinct and Groth16 proofs for any image, journal and exit code, through three under-constrained circuits (rv32im paging, recursion, Groth16 range checks): [GHSA-2hwm-f3w3-mqh4](https://github.com/risc0/risc0/security/advisories/GHSA-2hwm-f3w3-mqh4) | 3.2.0, the version measured here; 3.1.0 is affected |
| RISC Zero | 2026-11-11 | Critical | Have the Groth16 verifier accept a chosen invalid claim (GHSA-g6qg-9j8p-7j87) | |
| RISC Zero | 2025-10-01 | Critical | Break guest memory safety through `sys_read` (GHSA-jqq4-c7wq-36h7) | |
| RISC Zero | 2025-06-18 | Critical | Exploit an under-constrained zkVM circuit (GHSA-g3qg-6746-3mg9) | |
| RISC Zero | 2025-08-04, 2024-09-25 | Moderate, High | Exploit under-constrained division; multi-step instruction modes | |
| SP1 | 2026-10-11 | High | Have the native Rust verifier accept core and compressed proofs whose tensors' declared and stored lengths differ: [GHSA-p7v2-jjv3-8p8f](https://github.com/succinctlabs/sp1/security/advisories/GHSA-p7v2-jjv3-8p8f) | 6.8.1 |
| SP1 | 2026-04-11 | High | Build a recursive proof from a shard proof that the native verifier rejects (GHSA-63x8-x938-vx33, CVE-2026-40323) | 6.1.0 |
| SP1 | 2024-10-28 to 2025-06-03 | High (3), Moderate (1) | BabyBear range checks; cumulative sum observation; missing verifier checks and Fiat-Shamir observations; Plonky3 and verifier checks | Earlier versions |

SP1's repository lists eight audit reports, including one of SP1 Hypercube, the proof system of
version 6 ([audits](https://github.com/succinctlabs/sp1/tree/main/audits)). RISC Zero's security
repository ([audits](https://github.com/risc0/rz-security/tree/main/audits)) lists audits of these:

- its zkVM, two audits, from 2023 and 2024;
- its circuits;
- its Groth16 wrapper;
- its keccak and bigint precompiles.

Both projects run bug bounties, which found the two most recent SP1 bugs.

### How long a dispute holds withdrawals

A challenge must be opened within the checkpoint's 60-minute window. An open challenge holds that
checkpoint and every later checkpoint. The hold lasts until the challenge is resolved.

A watcher, a party that replays the log to check each checkpoint, replays a 100,000-command interval
in about 16 seconds. That rate is the 6,300 commands a second at which a recorded replay ran
(`ops/runbooks/restart-and-recovery.md`), so detection fits within the window.

The dispute narrows the disputed range by bisection, halving it in each round. Anyone can defend a
checkpoint. Each halving takes two moves. Each move may take up to 30 minutes, so a halving takes at
most an hour. Bisecting 100,000 commands takes about 17 halvings, which is at most about 17 hours.
The step's proof then has its 6-hour budget.

| | Bisection | Step's proof on the SEV-SNP host, SP1 | Step's proof, RISC Zero | Hold, SP1 |
| --- | --- | --- | --- | --- |
| A typical command | Up to 17 h | 35 min, measured | 2.1 h, measured | About 18 h |
| The costliest ordinary command measured | Up to 17 h | 1.5 h, measured | About 7.2 h, estimated at 3.4 times its largest proof, past the 6-hour budget | About 19 h |
| A mass event at 100,000 accounts | Up to 17 h | Far past 6 h until what it reads is limited | Far past 6 h until what it reads is limited | No limit until what it reads is limited |
| Option 3's segment game | Up to 36 h | Not available (RISC Zero's segments) | One segment, about 40 CPU-minutes | Not available in SP1; about 36 h in RISC Zero |
| Option 4's extra move | Up to 17.5 h | Within the 6-hour budget, up to about 300 more addresses (extrapolated to 4.3 times SP1's largest proof) | About 45 more addresses after a typical order, none after the close-out (estimated at 2.8 and 3.4 times its largest proof) | Up to about 23.5 h |

Withdrawals and claims proven against the held checkpoint, or a later one, wait that long.
Withdrawals and claims proven against an older checkpoint stay payable.

Counted from the checkpoint's posting, a challenge opened at the end of its 60-minute window adds an
hour. The verifier's transactions also add their blocks. There are 9 to 18 of them for RISC Zero's
proof and 58 for SP1's, as
[the verifier's gas](#verifying-the-proof-on-the-evm-without-a-pairing-wrapper) shows.

A dispute therefore ends about 19 to 25 hours after its checkpoint is posted. While a checkpoint is
younger than a day, withdrawals and distribution claims against it share a cap. At launch, the cap
is a tenth of the vault's USDC in any 24 hours. The cap stops applying once the checkpoint is a day
old. A dispute ends close to that one-day mark, and in the worst case after it.

## Method

### The step a proof covers

The study's guest is the step that a dispute's last move proves (`step/`). It works in seven stages:

1. It reads a witness. The witness holds the parent root, the command's bytes, and the engine's JSON
   encoding of the entries that the command may read. It also holds a part of the state tree, with
   the paths to every leaf of those entries and to every leaf that the command writes.
2. It checks that the part's root is the parent root. In the part, each subtree off the paths is
   given as its leaf when it holds one leaf, and by its two children's hashes otherwise
   (`step/src/trie.rs`).
3. It decodes the engine. It re-encodes every leaf of the entries given, as the engine's own root
   computation encodes them, and checks each against the part.
4. It rebuilds the derived indexes, as a trading server starting from a snapshot does
   (`Engine::rebuild_resting`, `Engine::restore_indexes`).
5. It applies the command with `Engine::apply`.
6. It writes every leaf that the command changed into the part, and takes the part's root, which is
   the post-state root.
7. It makes public the parent root, the post-state root, the hash of the command's bytes, and the
   hash and count of the events that the command emitted.

One patch, `patches/engine-core-witness.patch`, exposes the leaf writes from which a root is
computed, as keys and value hashes. `engine-core` otherwise keeps them private to the crate.
`scripts/prepare-core.sh` copies the source and applies the patch under `build/`.

The measurements were taken at two commits of this repository:

- The 1,000- and 4,000-account books and the mass events were measured at commit
  [`d5cd3f64a`](https://github.com/monkey-trading/engine/commit/d5cd3f64a), whose latest protocol
  version is V109. Its 100,000-account executions, witnesses and cycles are kept as the `-v109`
  files in `results/`.
- The 100,000-account books, the proofs and the cycles they prove were measured at commit
  [`3d2fdb356`](https://github.com/monkey-trading/engine/commit/3d2fdb356), whose latest protocol
  version is V111.

### Witnesses

Each command is captured from a book of the launch book's shape just before the command applies,
with the roots before and after it. The launch book is built by
`crates/core/tests/common/launch_book`, and the capture by `tests/commands.rs` and
`capture/capture.rs`.

The witness builder (`src/main.rs`) builds up to three witnesses from each capture, and runs each
through the step natively. A witness that gives the captured post-state root reproduces the
transition. The three witnesses are these:

- **Pruned:** the accounts that the command changed or names, and the state outside the accounts.
  That state includes every market, every pending and held deposit, and every pending markout. It
  leaves out each credited and staking reference that names no account the witness keeps.
- **Holders:** the pruned witness, plus every account that holds a position, an order or a binary
  option in the market the command prices, or in every market for a tick.
- **Full:** the whole state.

The books hold 1,000, 4,000 and 100,000 accounts (`a1k`, `a4k` and `a100k`). Each holds one command
of each kind that a checkpoint interval holds. The mass-event cases of
`crates/core/tests/mass_events_benchmark.rs` were captured at 1,000 and 4,000 accounts (`m1k` and
`m4k`).

### Cycles and proofs

The host programs (`hosts/`) run each guest in its zkVM, to execute it or to prove it. The guests
run in each zkVM's executor (`hosts/`, `scripts/execute.sh`), which reports the cycles of each phase
of the step. The SP1 guest is measured on SP1's patch of the `sha3` crate, which runs every keccak-f
permutation the engine takes on SP1's syscall (`guests/sp1-keccak`). Four commands were also
measured without the patch (`guests/sp1`).

Proofs run on the CPU only, one at a time, under a watchdog (`scripts/measure.py`). The watchdog
stops a run whose memory passes a cap, or whose time passes a limit. A failed sampler stops the run
too, and the record names it (`sampler_failed`). Memory is the physical
footprint on macOS and the resident set on Linux (`scripts/footprint.py`).

The watchdog records:

- the wall time;
- the CPU time of every thread;
- the peak memory;
- the load average.

`scripts/capped.sh`, which records the peak memory alone, produced the results from the Apple M5
Pro.

A loop guest (`guests/sp1-loop`, `guests/risc0-loop`) runs a loop for as many rounds as its input
says. It measures the size of each prover's final proof, which is the same for every program apart
from its public values. The loop guest's proof is also the second point of RISC Zero's line.

### Verification gas

The gas of a direct verifier is built up from the proof's measured size, and from the measured gas
of each operation that such a verifier repeats (`gas/`, `analysis/gas.py`).

The permutations that a verifier takes lie between one per 64 bytes and one per 32 bytes of RISC
Zero's seal, and are one per 32 bytes of SP1's proof. That is because a verifier compresses each
32-byte digest in one permutation, for either proof. It also absorbs 64 bytes of opened values in
one permutation at width 24 for RISC Zero, and 32 bytes at width 16 for SP1.

The estimate adds the calldata, and an estimated 2,000 to 10,000 multiplications in the extension
field for the verifier's algebra.

## Data and sources

- **The books** are synthetic. Each has the launch book's mix of accounts, positions and orders, at
  1,000, 4,000 and 100,000 accounts, with one command of each kind. The mass events come from the
  cases of `crates/core/tests/mass_events_benchmark.rs`.
- **The measurements** are in `results/`. The executions, witnesses and proofs are in JSON lines.
  The `exec-*.jsonl` files hold the executions' cycles. The `witnesses-*.jsonl` files hold a record
  of each witness built, and for the 100,000-account book, of its pruned witnesses only.
  `proofs-snp-host.jsonl` and `proofs.jsonl` hold the proofs' measurements.
- **The other results** are text files:
  - the host survey, `host-snp.txt`;
  - the books' counts, `book-counts.txt`;
  - the root's work at 100,000 accounts, `root_work_100k.txt`;
  - the gas parts, `gas-parts.txt`.
- **The cycles of each case** are in `cycles.csv`, as comma-separated values.
- **The witnesses and proofs themselves** are not kept. The commands under [Re-running](#re-running)
  write them again.
- **The hosts** are the SEV-SNP test host, surveyed in `host-snp.txt`, and an Apple M5 Pro with 15
  cores and 24 GB of memory.
- **The launch flow** of 87 commands a second comes from `ops/runbooks/sev-snp-host.md`. The replay
  rate of 6,300 commands a second comes from `ops/runbooks/restart-and-recovery.md`.
- **The gas parts** were measured in `gas/` and are summarised in `gas-parts.txt`.
- **The zkVMs** are SP1 6.10.0 and RISC Zero 3.2.0, with RISC Zero 3.1.0 for the earlier loop proof.
  Their security parameters come from `sp1-primitives`'s `fri_params` and from `risc0_zkp::QUERIES`
  in RISC Zero 3.1.0's crates.
- **The soundness record** comes from each project's GitHub security advisories, and the audits from
  the lists that each project's repository holds.
- **The quantum bound** is from Chiesa, Manohar and Spooner (2019), on succinct arguments in the
  quantum random oracle model.

## Limits

- **One host, one proof of each.** The proofs ran on one AMD EPYC 8224P, with 24 cores and 48
  hardware threads. A staging copy of the trading server ran beside them, in a confidential virtual
  machine of its own. So did a venue recorder, a program that recorded the price venues' feeds.
- **The host was not idle.** Its one-minute load average was 1.8 at the survey before any work, and
  10.7 when the first proof started, after the builds. Each proof was started with `nice -n 5`.
- **No variance was measured.** Each step was proved once in SP1, and RISC Zero's order was proved
  once.
- **CPU time counts each hardware thread as a CPU.** The host has 48 hardware threads but only 24
  physical cores. The 64-core figures are CPU time divided by 64. They are an upper bound on the
  speed-up, not a measurement.
- **SP1 ran with one worker of each kind.** Its defaults passed 56,000 MiB on the order, so its
  figures are for the settings under [Re-running](#re-running). Those settings kept about 25
  hardware threads busy and held 26,707 to 28,295 MiB. Other settings may change its wall time and
  memory. They may change its CPU time less.
- **RISC Zero's proofs of the close-out and of the whole state were not made.** Their times
  come from the line through RISC Zero's two proofs, a loop guest of 4.2 million padded cycles and
  the order of 119.5 million.
- **SP1's line passes through two proofs of the step,** at 25 and 86 million cycles. It is
  unmeasured below and above them.
- **RISC Zero 3.2.0's parameters were not re-read.** The post-quantum table's query counts and
  security levels are from 3.1.0's crates. The release notes of 3.2.0 list no change to them or to
  the precompiles, and name changes to three circuits and to the control root of its proofs.
- **Some operations run in software.** Keccak runs in software on RISC Zero, and secp256k1 recovery
  and ML-DSA-65 verification run in software on both. The precompiles that each zkVM offers would
  lower the cycle counts of those operations.
- **The witness is the engine's JSON,** re-encoded leaf by leaf, which is most of a step's cost. A
  binary encoding would cut it, and the study did not build one.
- **The smaller books were measured on the earlier commit.** The 1,000- and 4,000-account books and
  the mass events were measured at the earlier commit in [Method](#method). That commit's step had
  no check of the subtrees off a witness's paths, and its latest protocol version was V109.
- **The per-account lines are the earlier step's.** The committed step at the later commit costs
  more per command than the earlier step. At 100,000 accounts, the difference is 1.6 to 5.7 million SP1
  cycles and 19 to 61 million RISC Zero cycles (`exec-a100k.jsonl` against `exec-a100k-v109.jsonl`). The per-account lines through the smaller books, and
  the walks' figures built on them, were not re-measured.
- **The books are synthetic.** They have the launch book's mix at the scale stated, with one command
  of each kind. They are not a recorded log of launch flow.
- **The verifier's gas is built up from parts,** with the algebra estimated. No direct STARK
  verifier was written, and nothing was deployed to Arbitrum Sepolia.
- **Option 4's soundness is argued, not proven.** It rests on a property of `engine-core` that each
  command kind must be shown to keep. The captures are consistent with the property but test it
  thinly.
- **The captures test at most two supersets.** For each case, the full witness gave the captured
  post-state root. For price updates and ticks, the holders witness also gave it. No capture tests a
  family left open.
- **Option 4's list of what the root must commit rests on a hand audit** of how commands read each
  leaf kind. The read-mode and omission tests that
  [Checking the classification](#checking-the-classification) describes must check it.

## Re-running

You need macOS on Apple silicon or Linux on x86_64. `fetch-toolchains.sh` pins the zkVMs' toolchains
and `protoc` for those two platforms only. It stops on any other platform, which needs its own
archives and checksums.

You also need the following:

- Rust 1.88 or later, which the engine's code needs;
- a C compiler;
- Python 3;
- Foundry, for the gas parts.

The guest toolchains and `protoc` download at pinned tags, and each is checked against its SHA-256.

The commands run from the repository's root. `<repository>` is the root's absolute path. Every other
`<directory>` must be an absolute path too, since several commands change directory.

```shell
research/zkvm-replay/scripts/fetch-toolchains.sh <toolchains dir>
research/zkvm-replay/scripts/build-guests.sh <toolchains dir> <target dir>
```

Build the host programs in release mode, and build SP1's with
`PROTOC=<toolchains dir>/protoc/bin/protoc`. On a Mac without Xcode's Metal compiler, build RISC
Zero's with `PATH=<repository>/research/zkvm-replay/scripts/no-metal:$PATH`.

That stand-in compiles empty Metal kernels, which RISC Zero never loads when it proves on the CPU on
macOS. Linux needs no Metal stand-in.

```shell
(cd research/zkvm-replay/hosts/sp1 && CARGO_TARGET_DIR=<target dir>/host-sp1 cargo build --release --locked)
(cd research/zkvm-replay/hosts/risc0 && CARGO_TARGET_DIR=<target dir>/host-risc0 cargo build --release --locked)
```

Next, capture the commands, build the witnesses and execute them. A 100,000-account book's capture
takes about 3 GB of disk.

Building all of its witnesses, including the full ones, took 31 minutes on the SEV-SNP host and
peaked at 8 GB of memory (`host-snp.txt`). The pruned ones alone peaked at 11 GB on a laptop. The
results keep the pruned witnesses' records. The rollover's pruned witness holds nearly every
account, which is why the memory peaks so high.

```shell
cd research/zkvm-replay
ZKREPLAY_ACCOUNTS=1000 CAPTURE_DIR=<captures>/a1k cargo test --test commands -- --ignored --nocapture
MASS_ACCOUNTS=1000 CAPTURE_DIR=<captures>/m1k cargo test --test mass_events -- --ignored --nocapture \
  --test-threads=1 --skip mass_rekey mass_
cargo run --bin zkreplay-witness -- <captures>/a1k <witnesses>/a1k
ZKVMS="sp1-keccak risc0" CAP_MIB=8000 scripts/execute.sh <target dir> <witnesses>/a1k <results>/exec-a1k.jsonl
cp <witnesses>/a1k/witnesses.jsonl <results>/witnesses-a1k.jsonl
```

`execute.sh` will not overwrite an output file that already exists, so a re-run writes a fresh one.
`APPEND=1` adds several runs to one file. `CAP_MIB` runs each execution under that memory cap, and
records a stopped run's reason and peak.

The other books are captured and built the same way. The proofs below read the 100,000-account
book's pruned witnesses from `<witnesses>/a100k`:

```shell
ZKREPLAY_ACCOUNTS=4000 CAPTURE_DIR=<captures>/a4k cargo test --test commands -- --ignored --nocapture
ZKREPLAY_ACCOUNTS=100000 CAPTURE_DIR=<captures>/a100k cargo test --test commands -- --ignored --nocapture
MASS_ACCOUNTS=4000 CAPTURE_DIR=<captures>/m4k cargo test --test mass_events -- --ignored --nocapture \
  --test-threads=1 --skip mass_rekey mass_
for book in a4k a100k m1k m4k; do cargo run --bin zkreplay-witness -- <captures>/$book <witnesses>/$book; done
```

Execute each book's witnesses with `execute.sh` into `<results>/exec-<book>.jsonl`, and copy its
`witnesses.jsonl` to `<results>/witnesses-<book>.jsonl`. The committed results hold these runs:

- `a4k`: every witness under `ZKVMS=sp1-keccak`. RISC Zero ran only the cancel's and the price
  update's full witnesses, added with `APPEND=1` and the patterns `cancel.full` and
  `price_quiet.full`.
- `a100k`: the pruned witnesses alone, in both zkVMs, with the pattern `'*.pruned'`. Its
  `witnesses-a100k.jsonl` keeps only the pruned witnesses' records, the lines with
  `"variant":"pruned"`.
- `m1k`: every witness, in both zkVMs.
- `m4k`: under `ZKVMS=sp1-keccak`, every pruned and holders witness, and the first four full
  witnesses in name order.

The root's work at 100,000 accounts and the books' counts come from these commands:

```shell
ZKREPLAY_ACCOUNTS=100000 cargo test --test commands -- --ignored --nocapture | grep CAPTURED \
  > <results>/root_work_100k.txt                       # without CAPTURE_DIR, so the run times the root
python -I analysis/book_counts.py <captures> a1k a4k > <results>/book-counts.txt
```

The tables come from a results directory, which is `results/` for the figures here:

```shell
python -I analysis/summary.py <results>     # each case's cycles by book, and the cost of each account
python -I analysis/mass.py <results>        # the mass events
python -I analysis/cycles.py <results> > <results>/cycles.csv
python -I analysis/proving.py <results> proofs-snp-host.jsonl   # the proving tables and estimates
python -I analysis/proving_test.py          # its selection of runs and its line
python -I scripts/measure_test.py           # the watchdog: its tools checked, a failed sampler stops the run
```

Prove witnesses from the directory that holds them with `scripts/measure.py`. It runs the host
program under a memory cap in MiB, and appends one JSON line to a results file. The line holds:

- the wall time;
- the CPU time of every thread;
- the peak memory;
- the load average;
- the proof's size and cycles;
- `sampler_failed`, the error of a sampler that failed, in which case the run was stopped and is not counted.

The environment variable `MEASURE_TIMEOUT_S` sets a run's time limit, in seconds.

At its default settings, SP1's prover starts several workers with buffers. Together they passed
56,000 MiB on the 100,000-account order. The SP1 runs here therefore set one worker of each kind and
small buffers, which `results/proofs-snp-host.jsonl` records.

A loop guest's witness is eight bytes, the number of rounds as a little-endian integer. The commands
run in `<witnesses>`, the directory that holds `a100k/`. `<study>` is
`<repository>/research/zkvm-replay`.

```shell
cd <witnesses>
mkdir -p loop && python3 -I -c "open('loop/rounds-100000.bin','wb').write((100000).to_bytes(8,'little'))"
(export SP1_WORKER_NUM_CORE_WORKERS=1 SP1_WORKER_CORE_BUFFER_SIZE=1 SP1_WORKER_NUM_SPLICING_WORKERS=1 \
  SP1_WORKER_SPLICING_BUFFER_SIZE=1 SP1_WORKER_NUM_DEFERRED_WORKERS=1 SP1_WORKER_NUM_SETUP_WORKERS=1 \
  SP1_WORKER_SETUP_BUFFER_SIZE=1 SP1_WORKER_NUM_PREPARE_REDUCE_WORKERS=1 \
  SP1_WORKER_PREPARE_REDUCE_BUFFER_SIZE=1 SP1_WORKER_NUM_RECURSION_EXECUTOR_WORKERS=1 \
  SP1_WORKER_RECURSION_EXECUTOR_BUFFER_SIZE=1 SP1_WORKER_NUM_RECURSION_PROVER_WORKERS=1 \
  SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE=1 SP1_WORKER_NUMBER_OF_GAS_EXECUTORS=1 \
  ELEMENT_THRESHOLD=67108864 TRACE_CHUNK_SLOTS=2 MINIMAL_TRACE_CHUNK_THRESHOLD=4194304 \
  GAS_TRACE_CHUNK_SLOTS=1 GAS_TRACE_CHUNK_THRESHOLD=16777216
  for pair in order:order_open closeout:price_closeout; do
    name=${pair%%:*}; step=${pair#*:}
    python -I <study>/scripts/measure.py sp1-$name-a100k 56000 <results>/proofs-snp-host.jsonl \
      <target dir>/host-sp1/release/zkreplay-host-sp1 prove \
      <target dir>/sp1-keccak/riscv64im-succinct-zkvm-elf/release/zkreplay-guest-sp1-keccak \
      a100k/$step.pruned.bin compressed <proof dir>/sp1-$name.proof
  done)
python -I <study>/scripts/measure.py risc0-order-a100k 56000 <results>/proofs-snp-host.jsonl \
  <target dir>/host-risc0/release/zkreplay-host-risc0 prove \
  <target dir>/risc0/riscv32im-risc0-zkvm-elf/release/zkreplay-guest-risc0 \
  a100k/order_open.pruned.bin succinct poseidon2 20 <proof dir>/risc0-order.receipt
python -I <study>/scripts/measure.py risc0-loop-100k 56000 <results>/proofs-snp-host.jsonl \
  <target dir>/host-risc0/release/zkreplay-host-risc0 prove \
  <target dir>/risc0-loop/riscv32im-risc0-zkvm-elf/release/zkreplay-guest-risc0-loop \
  loop/rounds-100000.bin succinct poseidon2 20 <proof dir>/risc0-loop.receipt
```

The gas estimate needs the number of zero bytes in the SP1 proof file, which the host program does
not print. This command prints the file's size and its zero bytes:

```shell
python3 -I -c "b = open('<proof dir>/sp1-order.proof', 'rb').read(); print(len(b), b.count(0))"
```

The run names matter to `analysis/proving.py`. It reads the zkVM from a name's prefix. For a proof
that stopped before its host program printed, it reads the step from `-order-` in the name.

Measure the gas parts with `forge test -vv` in `gas/`. If you change the unrolled permutation, first
run `python -I gas/unrolled.py > gas/test/Unrolled.t.sol`. Compute the direct verifier's gas from a
seal's size with `python -I analysis/gas.py <risc0|sp1> <seal bytes> <zero bytes>`.

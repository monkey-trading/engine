# Proving engine-core's commands in a zkVM on CPUs

A replay dispute ends at one command: the two sides agree on the state before it and disagree on the
state after it, and a zero-knowledge proof of that command's step, made on CPUs and checked by a
contract with no pairing wrapper, decides between them. This study builds that step from
`engine-core`'s source for two RISC-V zkVMs, SP1 6.10.0 and RISC Zero 3.2.0, and measures what a
proof costs on CPUs, what the chain pays to check it, and whether a dispute settles while
withdrawals are held.

`engine-core` builds as a guest for both zkVMs from this repository's source, with one patch that
adds accessors reading out the leaf writes a root takes. At 100,000 accounts a typical command's
step is 21 to 36 million SP1 cycles and 92 to 217 million RISC Zero user cycles. The study's rule,
the zkVM with the fewer CPU-hours per step on the same host and SP1 if they are close, **picks
SP1.** On the SEV-SNP test host, SP1 6.10.0 proved an order in 14.4 CPU-hours (35 minutes of wall
time) and the close-out of an account holding every market in 38.8 CPU-hours (1 hour 31 minutes);
RISC Zero 3.2.0 proved the order in 76.7 CPU-hours (2 hours 7 minutes) and is estimated at about 260
for the close-out, about 7 hours, past the dispute's 6-hour proof budget (a line through its two
proofs, extended to 3.4 times its largest). SP1 needs 5.3 to 6.7 times
fewer CPU-hours per step. Its proof is 5.7 times the size, 1,272,705 bytes against 222,668, and its
direct verifier is estimated at 1.84 billion gas, 58 transactions, against 272 to 548 million gas
and 9 to 18 transactions. **The step as built does not prove the state's transition:** the step
checks the entries a witness gives against the state root, but nothing shows the witness holds every
holder, order, account entry or market the command reads, so a witness can leave out one that
changes the result, and the step then proves a false post-state root. Making the witness complete
needs a decision, and four options and their costs are below. Commands that walk every holder or
account, the rollover, the 10-minute emission period close and the other mass events, cost about 0.9
million SP1 cycles per account, and a crash's close-outs read thousands of accounts in one price;
each must first be bounded to a few hundred or a few thousand accounts a command. Both verifier
estimates are built up from measured parts at Arbitrum's 32 million gas a transaction, almost all of
it Poseidon2 hashing.

- [Results](#results)
- [Recommendation](#recommendation)
- [Method](#method)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

Cycles are each zkVM's own unit: SP1 counts RISC-V instructions, RISC Zero its user cycles, without
the paging it counts apart; a RISC Zero proof covers its segments padded to a power of two, about 6%
to 9% above the user cycles at 2^20-cycle segments (`padded_cycles` in the executions). Every file
named below is in `results/`. A **pruned** witness holds only the accounts a command changes or
names; it is the witness a dispute would carry if the root showed it complete, which today's root
does not, as [What stops a witness leaving out a member](#what-stops-a-witness-leaving-out-a-member)
shows.

### Cycles per command at 100,000 accounts

One command of each kind a checkpoint interval holds, on the launch book at 100,000 accounts, with
its pruned witness (`exec-a100k.jsonl`). These counts are the committed step's: it takes each
subtree off a witness's paths by its two children's hashes (see [What stops a witness leaving out a
member](#what-stops-a-witness-leaving-out-a-member)), which adds a keccak a subtree to each of the
two roots and 32 bytes a subtree to the witness. They were measured on `engine-core` at commit
`3d2fdb356`, protocol version V111, for the SEV-SNP host's proofs; the 1,000- and 4,000-account
books and the mass events below were measured on `d5cd3f64a`, V109, with the earlier step, which
with the engine's later versions costs about 1 to 6 million SP1 and 20 to 60 million RISC Zero
cycles less a command:

| Command | Events | Witness | SP1, keccak on its syscall | of which the transition | RISC Zero, keccak in software | RISC Zero segments of 2^20 |
| --- | --- | --- | --- | --- | --- | --- |
| Market order opening a position | 2 | 146 KB | 25.4M | 3.4M | 110.9M | 114 |
| Market order adding to an account in every market | 2 | 239 KB | 36.0M | 3.8M | 217.4M | 221 |
| Limit order that rests | 1 | 142 KB | 24.8M | 3.4M | 107.6M | 111 |
| Cancel | 1 | 142 KB | 23.2M | 1.7M | 102.1M | 105 |
| Deposit | 1 | 144 KB | 23.4M | 1.8M | 104.5M | 108 |
| Withdrawal | 3 | 144 KB | 24.8M | 3.2M | 108.8M | 112 |
| Price that moves nothing | 0 | 139 KB | 21.5M | 0.4M | 94.0M | 97 |
| Price closing out an account in every market | 36 | 237 KB | 86.1M | 53.3M | 370.1M | 386 |
| Signed admin command (benchmark rates) | 22 | 146 KB | 43.2M | 22.2M | 129.8M | 133 |
| Tick with nothing due | 0 | 137 KB | 21.3M | 0.4M | 92.0M | 95 |

A step that gives one or two accounts costs 20 to 22 million SP1 cycles before the command does
anything (32 to 33 million for an account holding every market): decoding the engine's JSON for the
state outside the accounts (7.0M), re-encoding and checking each leaf given (4.8M), writing the
leaves every root writes and those the command changes (4.7M), and the two roots (3.2M to 3.7M). The
transition itself is 0.4M for a quiet price, 1.7M to 3.8M for a signed request with its secp256k1
recovery, 22.2M for the signed admin command with its ECDSA and ML-DSA-65 checks, and 53M to close
out an account holding every market. On the earlier step, the same commands at 1,000 accounts cost
about 1 million cycles less in SP1 and 9 million less in RISC Zero than at 100,000, whose software
keccak makes the paths' seven extra levels cost more. SP1's keccak syscall halves a typical step: a
cancel at 1,000 accounts is 38.4M cycles with keccak in software and 20.3M on the syscall
(`exec-sp1.jsonl`).

A checkpoint interval at launch flow, about 100,000 commands over about 19 minutes at the 87
commands a second `ops/runbooks/sev-snp-host.md` projects, is about three quarters prices and a
quarter trading commands (the runbook's ten-times flow has ten times the trading and three times the
commands). Every ten minutes it also holds an emission period close, and once a day the rollover and
the staking epoch's close. These are the costliest commands it holds, as
[Commands whose work grows with state](#commands-whose-work-grows-with-state) shows.

The rollover at 100,000 accounts charges every position, so its pruned witness holds all but four of
the accounts, 414 MB. On an Apple M5 Pro (15 cores, 24 GB), with the earlier step and an 8,000 MiB
cap, SP1's executor passed the cap executing it, at 9,158 MiB, and was stopped, and RISC Zero's
guest ran out of its 3 GiB of memory on it after 35 minutes, under its default allocator, which
never frees; RISC Zero's reclaiming allocator, which costs extra cycles, was not tried.

### The whole state

A full witness costs about 0.91 million SP1 cycles and 4.5 million RISC Zero cycles per account,
almost all of it the witness check. At 1,000 accounts a cancel's full witness is 901M SP1 cycles, of
which 517M re-encode and hash the leaves, 216M decode the JSON, 110M rebuild the indexes and 1.7M
apply the command (`exec-a1k.jsonl`, `exec-a4k.jsonl`):

| Book | SP1, keccak on its syscall | RISC Zero, keccak in software |
| --- | --- | --- |
| 1,000 accounts, 11 commands | 0.90 to 0.96 billion | 4.58 to 4.80 billion |
| 4,000 accounts | 3.64 to 3.90 billion | 18.05 billion (a cancel and a quiet price) |
| Each account | 0.91 million | 4.48 million |
| 100,000 accounts, by the line through them | about 91 billion | about 450 billion |

Every command costs about the same with the whole state, since checking the state is nearly all of
it.

### Proving time and memory on CPUs

Proofs ran on the CPU alone, one at a time, on the SEV-SNP test host: an AMD EPYC 8224P (24 cores,
48 hardware threads), 93 GiB of memory and Ubuntu 26.04, with the trading server's staging guest
running beside them (`host-snp.txt`, `proofs-snp-host.jsonl`, `analysis/proving.py`). The host's
load average was 1.8 at the survey before any work (`host-snp.txt`); each run's one-minute load
average at its start still holds the threads of the work before it, builds or the previous proof.
The SP1 runs set one worker of each kind and small buffers (see [Re-running](#re-running)), because
SP1's defaults passed a 56,000 MiB cap on the order after 92 seconds, and 2 core workers and 2
recursion prover workers did after 127. CPU time is the user and system time of every thread, the 48
hardware threads each counted as a core:

| zkVM and proof | Program and input | Cycles | Wall time | CPU time | Peak memory | Proof |
| --- | --- | --- | --- | --- | --- | --- |
| SP1 6.10.0, compressed | the step, an order at 100,000 accounts | 25.4M | 34.6 min | 14.4 h | 26,707 MiB | 1,272,705 bytes |
| SP1 6.10.0, compressed | the step, the close-out of an account holding every market | 86.1M | 1 h 31 min | 38.8 h | 28,295 MiB | 1,272,705 bytes |
| RISC Zero 3.2.0, succinct, 2^20-cycle segments | the step, an order at 100,000 accounts | 110.9M (119.5M padded, 114 segments) | 2 h 07 min | 76.7 h | 9,457 MiB | 222,668-byte receipt |
| RISC Zero 3.2.0, succinct, 2^20-cycle segments | `guests/risc0-loop`, 100,000 rounds | 3.70M (4.19M padded, 4 segments) | 4 min 22 s | 2.6 h | 9,388 MiB | 222,668-byte receipt |

The close-out of RISC Zero was not proven: from the two RISC Zero runs it is estimated at about 260
CPU-hours, about 7 hours of wall time on this host, past the dispute's 6-hour proof budget and the
few hours this study allowed a proof; the estimate extends its line to 3.4 times its largest proof
(404.8M padded cycles against 119.5M). SP1's proof is 1,272,705 bytes for the order and for the
close-out, and 1,272,601 for a loop guest of 20,000 rounds, 104 bytes fewer, so its size depends on
the program only through its public values.

| | SP1 6.10.0, compressed | RISC Zero 3.2.0, succinct |
| --- | --- | --- |
| CPU-hours for the order step | 14.4 | 76.7 |
| Cycles per CPU-second, order step | 489 | 433 padded (402 user) |
| CPU time as a line through the two proofs of each, estimated | 4.2 h + 0.40 h a million cycles | 0 h + 0.64 h a million padded cycles |
| Hardware threads busy on average | 25 | 36 |
| Peak memory | 26,707 to 28,295 MiB | 9,457 MiB |

SP1's line through its two proofs has an intercept of 4.2 CPU-hours, but a loop guest of 20,000
rounds (about 0.3 million cycles, from the 1.6 million of 100,000 rounds) took 0.6 CPU-hours at one
core worker and one recursion prover worker with the other settings at their defaults, so SP1's cost
is not linear from zero and its line is fitted between the two steps, not below them. RISC Zero's
cost is in line with its padded cycles from 4 to 120 million. On the same host and the same step,
SP1 needs 5.3 times fewer CPU-hours for the order and 6.7 times fewer for the close-out (the RISC
Zero close-out estimated), and 3.7 times less wall time for the order while keeping fewer hardware
threads busy. `proofs.jsonl` holds RISC Zero 3.1.0's loop guest on an Apple M5 Pro at 2^18-cycle
segments, 816 padded cycles per CPU-second, 1.9 times this host's 433 at 2^20-cycle segments. The
study did not isolate the cause among the segment size, the cores (the host counts two hardware
threads for each of its 24) and the circuits.

The estimates for every command measured at 100,000 accounts follow from the two lines. The host
column divides CPU time by the hardware threads each prover kept busy, and the 64-core column by 64,
as if a core there did a hardware thread's work here and the prover kept every core busy; neither
was measured. Each line passes through two points, so it carries that uncertainty, and the rows
outside them are extrapolations: SP1's tick, below its 25.4M-cycle point; RISC Zero's rows above its
119.5M-cycle point, up to 3.4 times it; and both whole-state rows, about 1,060 times SP1's 86.1M-cycle
point (91 billion cycles) and about 4,060 times RISC Zero's 119.5M (485 billion).

| Step | SP1 cycles | SP1 CPU-hours | SP1, this host | SP1, 64 cores | RISC Zero padded cycles | RISC Zero CPU-hours | RISC Zero, this host | RISC Zero, 64 cores |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A tick with nothing due | 21.3M | 12.8 | 30 min | 12 min | 99.6M | 63.9 | 1.8 h | 1.0 h |
| A typical command (an order), measured | 25.4M | 14.4 | 35 min, measured | 14 min | 119.5M | 76.7 | 2.1 h, measured | 1.2 h |
| An order adding to an account in every market | 36.0M | 18.7 | 44 min | 18 min | 231.2M | 148.3 | 4.1 h | 2.3 h |
| The signed admin command | 43.2M | 21.6 | 51 min | 20 min | 139.5M | 89.5 | 2.5 h | 1.4 h |
| The costliest ordinary command measured (the close-out of an account holding every market) | 86.1M | 38.8 | 1.5 h, measured | 36 min | 404.8M | 259.7 | 7.2 h | 4.1 h |
| The whole state at 100,000 accounts, extrapolated (1,060 and 4,060 times the largest proofs) | about 91 billion | about 36,500 | about 1,440 h | about 570 h | about 485 billion | about 311,000 | about 8,570 h | about 4,860 h |

### Commands whose work grows with state

A command that walks every holder of a market, every account with a result or every staker carries
all of them in its witness under any option, so its proof grows with the book. The mass-event cases
of `crates/core/tests/mass_events_benchmark.rs` and the rollover at 1,000 and 4,000 accounts, each
with the smallest witness that gives its root, and the line through them at 100,000 accounts, where
the accounts walked keep their share of the book (`analysis/mass.py`; the 100,000-account column is
SP1 cycles):

| Case | Witness | Accounts given, 1,000 / 4,000 | Events at 4,000 | SP1 at 1,000 | SP1 at 4,000 | SP1 per account | SP1 at 100,000 | RISC Zero at 1,000 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Protocol activation | pruned | 0 / 0 | 1 | 19M | 19M |  |  | 65M |
| Binary settlement, first `Tick` | pruned | 1,001 / 4,001 | 17 | 328M | 1,454M | 0.38M | 37B | 1,508M |
| Binary settlement, second `Tick` | pruned | 0 / 0 | 0 | 8M | 8M |  |  | 37M |
| Crash closing out 20% | pruned | 244 / 977 | 6633 | 895M | 3,649M | 3.76M | 92B | 4,061M |
| Crash closing out 50% | pruned | 421 / 1,691 | 8391 | 1,172M | 4,715M | 2.79M | 117B | 5,087M |
| Dividend capture | holders | 1,000 / 4,000 | 7 | 853M | 3,449M | 0.87M | 87B | 4,374M |
| Dividend ex-date open | pruned | 552 / 2,186 | 2214 | 611M | 2,447M | 1.12M | 62B | 3,471M |
| Emission period close | pruned | 999 / 3,999 | 4000 | 954M | 3,900M | 0.98M | 98B | 4,779M |
| Senior notes epoch accrual | holders | 1,000 / 4,000 | 1 | 943M | 3,846M | 0.97M | 97B | 4,845M |
| Notes accrual after a gap, 1st command | holders | 1,000 / 4,000 | 7 | 1,011M | 4,103M | 1.03M | 103B | 4,984M |
| Notes accrual after a gap, 2nd command | holders | 1,000 / 4,000 | 5 | 995M | 4,093M | 1.03M | 103B | 4,960M |
| Notes accrual after a gap, 3rd command | holders | 1,000 / 4,000 | 2 | 961M | 3,934M | 0.99M | 99B | 4,885M |
| Split capture | holders | 1,000 / 4,000 | 7 | 853M | 3,448M | 0.87M | 87B | 4,372M |
| Split ex-date open | pruned | 552 / 2,186 | 29 | 733M | 2,865M | 1.30M | 72B | 3,860M |
| Staking epoch close | holders | 1,000 / 4,000 | 401 | 877M | 3,546M | 0.89M | 89B | 4,505M |
| Stress level 0 to 2 | pruned | 0 / 0 | 35 | 19M | 19M |  |  | 65M |
| Weekend gap start, none below margin | pruned | 1,000 / 4,000 | 16 | 929M | 3,786M | 0.95M | 95B | 4,672M |
| Weekend gap start, 20% below margin | pruned | 1,000 / 4,000 | 376 | 959M | 3,903M | 0.98M | 98B | 4,774M |
| Daily rollover | pruned | 996 / 3,996 | 12 | 918M | 3,738M | 0.94M | 94B | 4,650M |

Every walk costs 0.4 to 3.8 million SP1 cycles per account it carries, 37 to 117 billion SP1 cycles
at 100,000 accounts; a crash costs more per account because each close-out fills. The protocol
activation and the stress level change touch only market state and the derived indexes here, and
cost what an ordinary command does. At the rates measured here (`analysis/proving.py`), a 6-hour
proof carries about 390 accounts of these walks in SP1 at 0.9 million cycles each and about 50 in
RISC Zero at 4.5 million each on this host, and about 1,030 and 100 on 64 cores, all extrapolations
of the lines through the measured proofs: SP1's to 4.3 times its largest proof (86.1M cycles) on
this host and 11 times on 64 cores, RISC Zero's to 2.8 and 5.0 times its (119.5M padded
cycles). A binary payout is one holding, and the benchmark's book holds 3.6 a holder: a payout costs
about 0.10 million SP1 and 0.40 million RISC Zero cycles, so the same budget carries about 3,500
payouts in SP1 and 560 in RISC Zero on this host, and about 9,200 and 1,200 on 64 cores.

Each walk needs splitting to that many accounts a command first, each a protocol version. Splitting
the work is not enough: each command of a split walk must also read only its slice, so the state
must carry a committed cursor and a committed count of what is left. The binary settlement's split
(`MAX_BINARY_PAYOUTS_PER_COMMAND`, 50,000 payouts a command, 5 to 90 times what these rates carry)
takes its slice from the holders index and counts the holders left from it, so a command still reads
every unpaid holder; the senior notes' bound (`MAX_NOTE_EPOCHS_PER_COMMAND`, 4) limits epochs a
command, and each epoch still walks every holder. Both need the cursor and the count. The holders
witness of a capture or a close that runs on a `Tick` carries every market's holders, more accounts
than the command reads, so those rows overstate what a witness of its reads would cost.

### What stops a witness leaving out a member

The step checks that every leaf of every entry it is given is a leaf of the parent root, so a
witness cannot carry a false entry. It cannot tell that an entry is missing. The state root commits
each entry, but not the sets a command walks, nor which of an account's own entries exist:

- each market's holders and trigger books, the take-profit, stop-loss and trailing-stop books, and
  each owner's sub-accounts (`hot_indexes/`), the close-out index's keys (`closeout_index/`), and
  each market's resting-order index and binary holders (`MarketState::resting`,
  `MarketState::binary_holders`): all rebuilt from the accounts and left out of every leaf;
- an account's resting orders: each order is a leaf keyed by its order id alone, and the account's
  leaf counts its positions and binary holdings (`AccountLeaf::open_positions`) but not its orders;
- an account's other entries: its volume book, session keys, request nonce, toxicity score, stake,
  emission and distribution entries and the rest are leaves keyed by its address, which the step
  checks only when the witness gives them, so a witness can give an account without its volume book
  and the step computes as if it had none;
- the sets outside the accounts: the markets, each a leaf keyed by its id, which no leaf lists
  although `Engine::house_nav` and the house's exposure sum over every one, each market's markout
  spreads, a leaf of their own keyed by the market's id that every command reads, and likewise the
  sets a command walks, scans or tests for emptiness (option 4's description below classifies the
  leaf kind); a witness that leaves out a market with clients' unrealised PnL changes the NAV every
  cap and the house-loss trigger read.

A price that should close out an account, fill an order or fire a stop does none of it when the
witness leaves that account or order out, and the step proves the post-state root of the entries it
was given. The captures show it. A witness of the accounts a command changes or names passes every
check of the step, yet for the dividend's capture, the split's capture and the staking epoch's close
it gives another post-state root, because those commands read accounts they leave unchanged. The
senior notes' epoch accrual refused that witness only because it kept the notes' holdings while
leaving out the holders' accounts, whose leaves the holdings name; a witness that leaves out both is
not caught. Where the root commits an aggregate the step recomputes, it does catch a gap: the exit
terms' totals over every pending and held deposit fail to match when a deposit is left out. Binding
the command's events to the log's prefix, as the dispute's statement does, caught every omission
captured here, since each changed the events (the staking epoch close's pruned witness emits 1 event
instead of 101; the dividend capture's event counts the holders it captured), but it does not catch
one that changes only the state, as a market order filled for an account given without its volume
book can.

Even the full witness is complete only if the step also checks that every leaf of its part is a leaf
of an entry given; the step checks only that every leaf given is in the part. The part itself must
also show what each subtree off the paths holds, or a witness could pass a lone leaf off as a
subtree by its hash, and removing that leaf's sibling would leave it unlifted and give a false root.
The step takes each such subtree by its two children's hashes, hashed as a node, which no leaf's
domain-separated hash can match (`step/src/trie.rs`, with a test); the 100,000-account cycles and
proofs include that check, and the 1,000- and 4,000-account books and the mass events predate it, as
[Cycles per command at 100,000 accounts](#cycles-per-command-at-100000-accounts) says.

### Options for a complete witness

| Option | Protocol change | A step's proof at 100,000 accounts | Other cost |
| --- | --- | --- | --- |
| 1. The whole state in one proof | none | about 91 billion SP1 cycles or 450 billion RISC Zero cycles | executing it passed the 8,000 MiB cap in SP1's executor and ran RISC Zero's guest out of memory under its default allocator; proving it is estimated at 311,000 CPU-hours in RISC Zero and 36,500 in SP1, lines extended to about 4,060 and 1,060 times the largest proofs |
| 2. Commit the derived sets to the root in key order, so a witness proves a range complete | a version per set: the close-out keys, the trigger, level and trail books, the holders, the binary holders, each owner's sub-accounts, each account's orders, and the market ids and the other sets a command walks | the pruned witness's 21 to 86 million SP1 cycles, plus two paths per range | at the books' 4.5 positions and 8.2 to 8.6 resting orders an account (`book-counts.txt`), a 100,000-account book's sets add about 2.2 million leaves to today's 2.59 million (two ends of each position's close-out key, a holder per position, a trigger per order); a rollover re-keys every position, and moving a key in key order removes its old leaf and writes a new one, so about 1.8 million leaf writes beside its 100,000, and its root work grows from 0.78 s to about 15 s, twenty times, at the 7.8 µs a leaf measured here (`root_work_100k.txt`, from `tests/commands.rs` at 100,000 accounts run without `CAPTURE_DIR`, since a capture takes the post-state root itself); the index's keying rules and its keying allowance's queue become protocol |
| 3. Bisect into the zkVM's execution: RISC Zero proves each segment from a Merkle root of the guest's memory to the next, so the game narrows a disagreement over the full-state step to one segment | none | one 2^20-cycle segment, about 40 CPU-minutes at the rate above | each side executes the full-state guest, about 450 billion RISC Zero cycles, about 64 minutes at the 118 million cycles a second its executor ran here; about 19 more halvings, up to 19 more hours at 30-minute moves; RISC Zero 3.2.0 or later; the state must fit RISC Zero's 3 GiB guest memory, which the 100,000-account state overflowed with the default allocator |
| 4. A witness from each side: each posts the addresses it says the command reads, at most N with their families, and the step proves their union | one version: a leaf of its own keyed by each account's address counting its resting orders, which leaves the account leaf, and so the vault's exit verifier, unchanged; the market ids and a count of each set a command walks, the notes queue's head and tail among them; a count or flag for each set outside the addresses a command tests for emptiness; for the scans, a count of the legacy credited references, the legacy principals in an ordered range or counted by transaction, the custody receipts' indexes (the live receipts above the finalised frontier by deposit id with the missing-id runs and their principals, the terminal holds, and the unfinalised receipts in block order) and, for the awards, an advisory lookup keyed case-folded, the next id and a queue of those unpaid; and a test that fails on a leaf kind with no classification, the authority on what the root commits | the pruned witness plus up to 2N addresses, about 0.9 million SP1 cycles each, plus a path for each leaf kind keyed by each address (its withdrawal approvals only at the keys a command reads or creates), for each kind keyed by each committed market id (the market and its markout spreads), for each leaf keyed by a given entry's key, for each key a command looks up and for each committed count, flag or structure it reads, each proved present or absent | one more move in the game; every command's reads bounded by N, walks, price commands and activations alike; on the SEV-SNP host the costliest ordinary command measured proves in SP1 in 1.5 hours at N = 0, leaving about 4.5 hours, room for about 300 more addresses at 0.9 million cycles each (N about 150, estimated), with N chosen from the time left; sound only while an address outside a family-closed superset of a command's reads never changes its result |

Option 4 decides by the union: the honest side lists every address the command reads, an account's
or a staker's, which it finds by replaying natively, and adding genuine addresses to that list does
not change the step's result, so the side whose claimed root equals the union's proven root wins.
What it needs is that every genuine superset of the addresses a command reads, closed under
families, gives the same result: whether an account is closed out, filled or fired depends only on
entries the command reads (its own, its family's and the committed market state), so an account
outside those reads is keyed, found safe and left alone. The close-out index relies on the same
property for close-outs, which its test oracle checks; fills and triggered orders have no such
check.

The union must be closed under families. From protocol version V98 an account's volume tier counts
its owner's and sibling sub-accounts' volume books, and its toxicity add-on is its owner's, so its
tier and add-on, and with them its stops' closing price, depend on its family. A liar could
otherwise list a genuine sub-account without its owner, drop it to a lower tier and fire a stop the
full state does not fire. The step therefore adds each listed account's owner, named by its
sub-account leaf, and each of the owner's sub-accounts, whose addresses derive from the factory at
indexes 0 to 9, each proven present or absent. Family members count toward N, so one listed account
can cost eleven.

Each address in the union must also be complete: the step derives the key of each leaf kind keyed by
the address, and of its levels and open times from its counted positions, and requires each leaf
given or proven absent; only its orders, keyed by a global order id, need a count, kept in a leaf of
its own so the account leaf the vault's exit verifier rehashes stays as it is. Its withdrawal
approvals, keyed by the address and a payout nonce, stay out of that: a command only creates an
approval at a fresh nonce, so the step authenticates only the approval keys a command reads or
creates and leaves the address's earlier approvals in opaque subtrees, or an address padded into a
list would carry its whole withdrawal history. An address need not hold an account: a staker with no
trading account is listed by its address the same way.

Each committed market id is complete in the same way: the step derives the keys of its market leaf
and of its markout spreads and requires each given or proven absent. Every command reads the
spreads: `sample_markout_spreads` walks each market's spread history at every 5-second grid point
and the open spread entries between them, and scoring a markout that has come due divides by its
market's trailing spread, or by the market's floor where that is higher. A witness that leaves out a
market's spreads starts that market's history again and scores its markouts against the floor, which
moves toxicity scores and the add-on in every stop they price without changing an event.

A set keyed by an address is the union's business. A command that walks one, as the emission period
close walks the period results, the staking epoch close the stakes, a carried genesis's last part
the entitlements and stakes, and an activation the set it migrates (every session key at V42, every
sub-account link at V98), reads every member, so the honest side lists them all. A command that
tests one for emptiness, as a carried genesis tests the accounts, entitlements, stakes and
distributions and opening the senior notes tests the accounts, reads no member natively, so the
honest side must list one member of each such set that is not empty, which the union then holds; no
count is needed.

Outside the addresses, what the step needs depends on how a command reads each leaf kind, not on the
set. A hand reading of the commands puts the leaf kinds of `crates/core/src/merkle/` in the classes
below, a kind read in several ways in each of its rows; the reading can miss a read, and the build's
mechanical test, not this table, decides what the step needs:

| How commands read it | Leaf kinds | What the step needs |
| --- | --- | --- |
| Given whole | the remaining state; the exit terms; the senior notes' market leaf, written at every root | the leaf, checked against the root |
| Keyed by an address | account, request nonce, entitlement, period result, distribution, stake, session keys, emission ledger, toxicity score, volume book, eligibility, reversed deposits, sub-account link and note holding; by address and market, position, binary holding, open time and levels; resting order, keyed by its order id | each derived from each address in the union, given or proven absent: positions and binary holdings against the account leaf's count, open times and levels from them, resting orders against the new count leaf |
| Keyed by a committed market id | market; markout spreads | each derived from each market id, given or proven absent |
| Keyed by a given entry's key | a receipt's unfinalised credit; a pending or held deposit's record | given or proven absent beside the entry |
| Looked up or created at a key the command names or derives | credited reference, staking reference, corporate reference, receipt, receipt index (by transaction), legacy principal, pending deposit, held deposit, request nonce under a session key's address; withdrawal approval, at the fresh payout nonce a command creates it at | a path, present or absent, for that key alone |
| Tested for emptiness | credited references, receipts, staking references, awards, legacy principals, pending deposits, held deposits; and, keyed by address, accounts, entitlements, stakes and distributions | a committed count or flag; for a set keyed by an address, one member listed by the honest side |
| Scanned | credited references, for legacy ones; legacy principals, by transaction; receipts, through the indexes rebuilt from them; awards | a committed count of legacy credited references; the legacy principals in an ordered range, or a count a transaction; the receipts' indexes, committed; for awards, an advisory lookup keyed case-folded, the next id and a queue of those unpaid |
| Walked | markets and their markout spreads, complete through the market ids; pending markouts; withdrawal queue; pending corporate actions; note redemptions; pending and held deposits, which the exit terms total at every root and V91's activation walks to write each one's record leaf; and, keyed by address, accounts (a staking epoch close's reserve for reversals reads every account, and V22's activation sums every balance), period results, stakes, entitlements, session keys, sub-account links and note holdings | the set whole against a committed count, or for the note redemptions their queue's head and tail; for the root's bookkeeping alone, the deposits' totals carried forward from the exit terms, adjusted by the deposits a command changes, but a walk, a migration's included, needs the deposits whole against a count or range, since leaving one out keeps the totals; a set keyed by an address, every member listed by the honest side |

The credited, staking and corporate references, the receipts, the receipt index and the withdrawal
approvals are retained history and only grow, and the launch book alone holds 100,000 credited fund
references, about 2 MB, so a step must never need them whole; the legacy principals and the pending
and held deposits also lose members, by adoption, screening and reversal. An unsigned operator
command is refused once the credited references or the receipts are not empty; opening the senior
notes, once the credited references or the accounts are not; a carried genesis, once the staking
references, awards, credited references, receipts, pending or held deposits, accounts, entitlements,
stakes or distributions are not; and the legacy-credit migration, once the legacy principals or the
receipts are not. The senior notes' redemption queue is read at its ends, its first ticket to pay
and its last to date the next, and a holding does not name its ticket, so the queue's head and tail
are committed with it. The scans:

- Approving an award scans every award for the same advisory, compared ignoring ASCII case, and
  takes the next id from the set's length, and paying awards scans for those still owed. A lookup
  keyed on the exact advisory would accept a duplicate the engine refuses, so the lookup is keyed on
  the case-folded advisory.
- Every root writes the exit terms from indexes rebuilt from every retained receipt
  (`exit_deposit_frontier`): the cursor past the highest live deposit id, the missing-id runs below
  it with the last principal recorded at each, and the live receipts' principal. A reversed receipt
  above the frontier leaves its id's principal in those runs, though no live receipt holds it.
  Custody credits read the same indexes and the terminal holds by transaction, and a frontier's
  advance reads the first unfinalised receipt in block order. One receipt cannot rebuild any of
  them, so they must be committed, the missing-id runs and their principals included, or a step that
  changes no receipt, no frontier and no rule that derives them carries those fields forward from
  the pre-state's exit-terms leaf. An activation that changes such a rule, as V39 changed which
  missing ids the unheld principal leaves out, supplies the custody data instead. The live receipts
  grow with the receipts not yet final, the terminal holds with the receipt history retained.
- Activating custody finality scans the credited references for legacy ones, and the legacy
  migration compares them with the credits it is given, which a committed count of legacy credited
  references settles. Every custody credit whose reference is not itself a legacy one tests whether
  any legacy principal shares its receipt's transaction (`adopt_legacy_deposit`), which needs the
  legacy principals in an ordered range or a count a transaction.

Each count, flag, id or queue end is a small fixed leaf written by the commands that change it; the
advisory lookup, the award queue, the legacy principals by transaction and the receipts' indexes
grow with what they hold. The step's cost for each is a path, or the walked set it already carries.

This classification is a hand audit of the leaf kinds and of the reads it found commands making of
them, not a proof that it is complete. Option 4's build must check it mechanically: each leaf kind
classified by how commands read it, the step requiring each derived key's leaf given or proven
absent, and a test that fails on a leaf kind with no classification, as `tests/root_coverage.rs`
fails on a leaf of the engine's encoding that the root does not bind. That test, not this table, is
the authority on what the root must commit.

The state outside the accounts was 95 KB in every pruned witness here at 1,000 to 100,000 accounts
because the pruning drops each credited and staking reference that names no kept account; the senior
notes' witnesses, which keep every holding, came to 184 to 491 KB. Either side may pad its list with
genuine addresses, so the step's cost is the pruned witness plus 2N addresses.

Every command's reads must fit N, not only the walks: the liar chooses which command to dispute. A
price that closes out, fills or fires across many accounts reads them all, and the crash closing out
20% read 977 accounts at 4,000, about 24,000 at 100,000 by the line through them. Bounding such a
price defers the close-outs past N to later commands while the price keeps moving, which changes who
absorbs the loss: a change to the protocol's risk, apart from the cursor splits of walks. An
activation's migration walks the set it migrates, which must be complete by a committed count or
range, not by an aggregate over it, so a version that migrates a set larger than N splits its
migration too.

### Building engine-core as a guest

`engine-core` builds for both zkVMs' targets from this repository's source: SP1's
`riscv64im-succinct-zkvm-elf` and RISC Zero's `riscv32im-risc0-zkvm-elf`, each with the zkVM's own
Rust toolchain (`scripts/build-guests.sh`, about three minutes a guest). Both targets have `std`, so
`serde_json`, `alloy-primitives`, `k256`'s secp256k1 recovery for EIP-712 requests and the `ml-dsa`
0.1.2 verifier for the operator's hybrid admin signatures compile as they do for the trading server.
The build sets what each zkVM's SDK sets: atomics lowered to plain loads and stores,
`panic = abort`, and getrandom's custom backend, which the engine never calls. The guest keeps the
trading server's overflow checks. The guest ELFs are 9.6 MB (SP1) and 8.7 MB (RISC Zero)
(`host-snp.txt`).

SP1 executed every witness of the 1,000- and 4,000-account interval books and of the 1,000-account
mass events, the 4,000-account mass events' witnesses in the table above, and the 100,000-account
pruned witnesses but the rollover's; RISC Zero executed every witness of the 1,000-account books,
two full witnesses at 4,000 accounts and the same 100,000-account witnesses. Each ran to completion.
The hosts record the output's first word, the parent root; the same step run natively gives the
captured post-state root for every witness but the pruned ones the completeness section names.

The one patch adds a module of accessors that read out the leaf writes a root computation takes, as
keys and value hashes; it changes no transition and no root, and only the step calls it. The
precompiles each zkVM offers for what the engine hashes and checks:

| Operation in the engine | SP1 6.10.0 | RISC Zero 3.2.0 | Used here |
| --- | --- | --- | --- |
| keccak-256 (state tree, EIP-712, events) | keccak-f syscall, through SP1's patch of `sha3` 0.10 | keccak circuit (`sys_keccak`), proved apart and joined as an assumption | SP1's, which halves a typical step |
| SHA-256 (the command prefix) | SHA-256 extend and compress syscalls, through SP1's patch of `sha2` | SHA-256 accelerator, through RISC Zero's patch of `sha2` | not needed by the step as built |
| secp256k1 recovery (signed requests) | secp256k1 add, double and decompress syscalls, through SP1's patch of `k256` | 256-bit modular arithmetic (`bigint2`), through RISC Zero's patch of `k256` | not tried: the engine depends on `k256` 0.14 |
| ML-DSA-65 verification (admin commands) | none; its SHAKE could use the keccak syscall | none | no: `ml-dsa` 0.1.2 hashes with `sha3` 0.11, which SP1's patch does not cover |

### Verifying the STARK on the EVM, with no pairing wrapper

Neither zkVM ships a contract that checks its STARK directly; both verify on the EVM through a
Groth16 or PLONK wrapper over BN254, which the design rules out. A direct verifier rehashes, with
the zkVM's own hash, every Merkle path and opened row in the proof. Both zkVMs hash with Poseidon2
over a 31-bit field, which the EVM has no precompile for. Measured on solc 0.8.36 and the Cancun EVM
(`gas/`):

| Operation | Gas |
| --- | --- |
| A Merkle node by keccak-256 / by SHA-256 (precompile) | 245 / 678 |
| A multiplication in BabyBear's degree-4 extension | 1,120 |
| A Poseidon2 permutation, width 16, in Solidity with memory arrays, simplified linear layer | 150,143 |
| A Poseidon2 permutation, width 16, looped in assembly, simplified linear layer (BabyBear / KoalaBear) | 92,767 / 110,448 |
| A Poseidon2 permutation fully unrolled in assembly with Plonky3's linear layers: BabyBear width 16, BabyBear width 24 (RISC Zero's), KoalaBear width 16 (SP1's) | 42,555; 76,606; 45,665 |

Each permutation is a stand-in with arbitrary round constants and diagonal: it measures gas and is
not a hash. The unrolled ones take Poseidon2's rounds and linear layers as Plonky3 builds them, an
external layer before the first round and after each full round and the internal layer after each
partial round; the looped ones use a cheaper linear layer and understate their gas. Unrolled, each
fills a contract of its own: 22,428 bytes for BabyBear at width 16, 24,352 for KoalaBear and 40,606
for BabyBear at width 24, which is over EIP-170's 24,576-byte limit. Real constants are wider than
the stand-in's, so even the width-16 ones come to the limit, and RISC Zero's splits across two
contracts or loops, at a cost the estimate below leaves out.

Each proof has the same size for every program but for its public values (RISC Zero's receipt for
the loop guest and the step alike; SP1's for a loop guest 104 bytes smaller than for the order and
the close-out), so the measured size is the step's (`proofs-snp-host.jsonl`); `analysis/gas.py`
builds the verifier's gas from it:

| Proof | Seal | Calldata | Poseidon2 permutations | Gas, unrolled hash | Transactions at Arbitrum's 32 million gas |
| --- | --- | --- | --- | --- | --- |
| RISC Zero 3.2.0 succinct | 222,668 bytes | 3.5 million gas | 3,479 to 6,958 | 272 to 548 million | 9 to 18 |
| SP1 6.10.0 compressed | 1,272,705 bytes (15,005 zero, counted on the order's proof, `proof_zero_bytes`) | 20.2 million gas | 39,772 | 1,839 to 1,848 million | 58 |

RISC Zero's calldata takes the 1,340 zero bytes counted in the 3.1.0 receipt, which the 3.2.0
receipt's count may differ from; 100 zero bytes more or fewer move it by 1,200 gas. A direct
verifier of either proof does not fit one Arbitrum transaction, so it splits the check: one
transaction draws the Fiat-Shamir challenges and stores them, and the others each check a share of
the queries' paths against them. SP1's compressed proof opens 124 queries to RISC Zero's 50, with a
permutation at 60% of RISC Zero's gas, and is 5.7 times the size, so its verifier is estimated at 3
to 7 times RISC Zero's gas; its 1.27 MB of calldata alone costs more than 20 million gas, which no
single transaction at 32 million gas can carry with the check. The permutation count for SP1 takes
one per 32 bytes of the file, which includes its small header and public values. Arbitrum caps a
block's execution gas at 32 million, so no transaction can use more; the calldata's price on the
parent chain comes on top.

### Post-quantum security

Both proofs are STARKs whose only cryptographic assumption is the hash, Poseidon2 over a 31-bit
field, modelled as a random oracle. No discrete logarithm or pairing appears unless a SNARK wrapper
is added, which the design rules out, so Shor's algorithm breaks neither. A quantum adversary
searching the Fiat-Shamir transcript for a lucky set of queries gains Grover's square-root speed-up:
the known bound for such arguments in the quantum random oracle model (Chiesa, Manohar and Spooner,
2019) loses up to half the bits of query soundness, the same factor symmetric keys lose.

| | SP1 6.10.0 compressed | RISC Zero 3.2.0 succinct |
| --- | --- | --- |
| Hash | Poseidon2 over KoalaBear, width 16 | Poseidon2 over BabyBear, width 24 |
| Commitment | basefold over multilinear polynomials, rate 1/4 | FRI, rate 1/4, folding by 16 |
| Queries and grinding | 124 queries and 16 bits of proof of work | 50 queries, no grinding |
| Classical security claimed | 100 bits, with the query count chosen for the unique-decoding regime, which has a proof (`sp1-primitives`'s `fri_params`) | 97 bits, conjectured under the ethSTARK toy-problem conjecture, at 2^20-cycle segments (`risc0_zkp::QUERIES`) |
| Query soundness against a quantum adversary, by the halving bound | about 50 bits | about 48 bits, conjectured |

The figures above are the query terms. Doubling the queries raises only those, at about twice the
proof size and verification gas: both systems also draw their algebraic challenges from a degree-4
extension of a 31-bit field, about 124 bits, which the same halving leaves near 62 bits, so more
queries alone do not reach 100 bits against a quantum adversary. That needs a larger extension field
too, and an analysis of every term together, which this study did not do. Both pin the counts as
constants in their crates, so a change means forking the prover and its recursion circuits.

### Soundness record

Both zkVMs have had bugs that let a prover make a proof of a false statement, each fixed in a
release. From each project's GitHub security advisories:

| zkVM | Published | Severity | What a prover could do | Fixed in |
| --- | --- | --- | --- | --- |
| RISC Zero | 2026-12-15 | Critical | forge composite, succinct and Groth16 receipts for any image, journal and exit code, through three under-constrained circuits (rv32im paging, recursion, Groth16 range checks): [GHSA-2hwm-f3w3-mqh4](https://github.com/risc0/risc0/security/advisories/GHSA-2hwm-f3w3-mqh4) | 3.2.0, the version measured here; 3.1.0 is affected |
| RISC Zero | 2026-11-11 | Critical | have the Groth16 verifier accept a chosen invalid claim (GHSA-g6qg-9j8p-7j87) | |
| RISC Zero | 2025-10-01 | Critical | break guest memory safety through `sys_read` (GHSA-jqq4-c7wq-36h7) | |
| RISC Zero | 2025-06-18 | Critical | an under-constrained zkVM circuit (GHSA-g3qg-6746-3mg9) | |
| RISC Zero | 2025-08-04, 2024-09-25 | Moderate, High | under-constrained division; multi-step instruction modes | |
| SP1 | 2026-10-11 | High | have the native Rust verifier accept core and compressed proofs whose tensors' declared and stored lengths differ: [GHSA-p7v2-jjv3-8p8f](https://github.com/succinctlabs/sp1/security/advisories/GHSA-p7v2-jjv3-8p8f) | 6.8.1 |
| SP1 | 2026-04-11 | High | build a recursive proof from a shard proof the native verifier rejects (GHSA-63x8-x938-vx33, CVE-2026-40323) | 6.1.0 |
| SP1 | 2024-10-28 to 2025-06-03 | High (3), Moderate (1) | BabyBear range checks; cumulative sum observation; missing verifier checks and Fiat-Shamir observations; Plonky3 and verifier checks | earlier versions |

SP1's repository lists eight audit reports, one of SP1 Hypercube, the proof system of version 6
([audits](https://github.com/succinctlabs/sp1/tree/main/audits)). RISC Zero's security repository lists two audits of its zkVM (2023
and 2024) and audits of its circuits, its Groth16 wrapper and its keccak and bigint precompiles
([audits](https://github.com/risc0/rz-security/tree/main/audits)). Both run bug bounties, which
found the two most recent SP1 bugs.

### The hold a dispute needs

A challenge must open within the checkpoint's 60-minute window, and once open it holds that
checkpoint and every later one until it resolves. A watcher replays a 100,000-command interval in
about 16 seconds at the 6,300 commands a second a recorded replay ran
(`ops/runbooks/restart-and-recovery.md`), so detection fits the window. With anyone able to defend
and 30-minute moves, bisecting 100,000 commands takes about 17 halvings, at most about 17 hours, and
the step's proof then has its 6-hour budget:

| | Bisection | Step's proof on the SEV-SNP host, SP1 | Step's proof, RISC Zero | Hold, SP1 |
| --- | --- | --- | --- | --- |
| A typical command | up to 17 h | 35 min, measured | 2.1 h, measured | about 18 h |
| The costliest ordinary command measured | up to 17 h | 1.5 h, measured | about 7.2 h, estimated at 3.4 times its largest proof, past the 6-hour budget | about 19 h |
| A mass event at 100,000 accounts | up to 17 h | far past 6 h until bounded | far past 6 h until bounded | unbounded until bounded |
| Option 3's segment game | up to 36 h | not available (RISC Zero's segments) | one segment, about 40 CPU-minutes | not available in SP1; about 36 h in RISC Zero |
| Option 4's extra move | up to 17.5 h | within the 6-hour budget up to about 300 more addresses (extrapolated to 4.3 times SP1's largest proof) | about 45 more addresses after a typical order (estimated at 2.8 times its largest proof), none after the close-out (estimated at 3.4 times) | up to about 23.5 h |

Withdrawals and claims proven against the held checkpoint or a later one wait that long, and older
checkpoints stay payable. Counted from the checkpoint's posting, a challenge opened at the end of
its 60-minute window adds an hour, and the verifier's transactions (9 to 18 for RISC Zero's proof,
58 for SP1's, as [the verifier's gas](#verifying-the-stark-on-the-evm-with-no-pairing-wrapper)
shows) add their blocks, so a dispute ends about 19 to 25 hours after the checkpoint posts: close to
the day after which payments against a checkpoint are no longer capped, and past it in the worst
case.

## Recommendation

For the replay dispute's build, which waits on this study:

1. **Decide how the step's witness is made complete.** As built, the step proves the transition of
   the entries it is given, and a liar could prove a false root by leaving out an account, an order,
   one of an account's own entries or a market. The study recommends option 4, a witness from each
   side whose union, closed over each account's family, the step proves. It needs one protocol
   version: a leaf of its own counting each account's resting orders; the market ids and a count of
   each set a command walks, the notes queue's head and tail among them; a count or flag for each
   set outside the addresses a command tests for emptiness; and, for the scans, a count of the
   legacy credited references, the legacy principals in an ordered range or counted by transaction,
   the custody receipts' indexes (the live receipts above the finalised frontier by deposit id with
   the missing-id runs and their principals, the terminal holds and the unfinalised receipts in
   block order), and for the awards an advisory lookup keyed case-folded, the next id and a queue of
   those unpaid. It keeps today's account leaf, indexes and exit verifier, and costs a step the
   pruned witness plus up to 2N addresses and a presence or absence proof for each leaf kind keyed
   by each address or by each committed market id (the market and its markout spreads, which every
   command reads), for each leaf keyed by a given entry's key, each key a command looks up and each
   committed count, flag or structure it reads; an address's withdrawal approvals are authenticated
   only at the keys a command reads or creates. The classification of the leaf kinds behind that
   list is a hand audit, not a proof of completeness, so the build must check it mechanically: each
   leaf kind in `crates/core/src/merkle/` classified by how commands read it, the step requiring
   each derived key's leaf given or proven absent, and a test that fails on a leaf kind with no
   classification, as `tests/root_coverage.rs` fails on a leaf the root does not bind. That test,
   not this list, decides what the root commits. On the SEV-SNP host the costliest ordinary command
   measured proves in SP1 in 1.5 hours at N = 0, so N is chosen from the 4.5 hours left, about 300
   more addresses, an extrapolation of SP1's line to 4.3 times its largest proof. Its soundness
   rests on the property that every genuine superset of the addresses a command reads, closed under
   families, gives the same result; the build must argue it for every command kind and keep a
   differential test for each (the union of a pruned witness with random genuine accounts and their
   families giving the same root, and a listed sub-account without its owner refused), beside a test
   that a witness missing one of an account's or a market's entries is refused. Option 4 also needs
   every command's reads bounded by N, price commands and activations included, which item 3 covers.
   Option 2 gives the same proof size on a structural guarantee, at the cost of about 2.2 million
   more leaves, a protocol version per derived set and about twenty times the rollover's root work;
   it is the choice if a property of the engine's code is not an acceptable basis for a soundness
   argument. Options 1 and 3 do not work at 100,000 accounts: option 1 is estimated at 311,000
   CPU-hours a proof in RISC Zero and 36,500 in SP1 (extrapolations of the lines to about 4,060 and 1,060 times
   the largest proofs), and option 3 adds up to 19 hours to the hold
   and ties the game to RISC Zero's segment format and its 3 GiB guest memory, which the
   100,000-account state ran out of under the default allocator.
2. **Use SP1 6.10.0 for the step's proof.** The rule is the zkVM with the fewer CPU-hours per step
   on the same host, SP1 if they are close. On the SEV-SNP host SP1's compressed proof took 14.4
   CPU-hours (35 minutes) for the order at 100,000 accounts and 38.8 (1 hour 31 minutes) for the
   close-out of an account holding every market; RISC Zero 3.2.0's succinct proof took 76.7
   CPU-hours (2 hours 7 minutes) for the order and is estimated at 260 for the close-out, about 7
   hours, a line extended to 3.4 times its largest proof. SP1 needs 5.3 to 6.7 times fewer CPU-hours, so the two are not close and the rule picks
   SP1. It also runs the engine in 0.17 to 0.33 of RISC Zero's cycles (its keccak syscall and 64-bit
   registers), though the two count cycles in different units; claims 100 bits of security with
   queries chosen for the proven regime against RISC Zero's 97 conjectured; gives the guest a 48-bit
   address space against RISC Zero's 3 GiB; and fixed its latest bugs in releases before the one
   measured. What SP1 costs instead is verification: its compressed proof is 1,272,705 bytes against
   222,668, and its direct verifier is estimated at 1.84 billion gas, 58 transactions at Arbitrum's
   32 million gas, against 272 to 548 million and 9 to 18 for RISC Zero (item 5); and its prover
   held 26,707 to 28,295 MiB at the settings used against RISC Zero's 9,457 MiB, which the host's 93
   GiB holds. RISC Zero 3.2.0 remains the alternative if the gas of verification outweighs the
   CPU-hours of proving.
3. **Bound every command's reads first**, each a protocol version. The walks, from the list under
   [Commands whose work grows with state](#commands-whose-work-grows-with-state), split across
   commands with a committed cursor and a committed count of what is left, so that each command
   reads only its slice. The emission period close comes first: it runs every ten minutes over the
   accounts with a result in the period. At the measured rates a 6-hour proof carries about 390
   accounts of these walks in SP1 on the SEV-SNP host and about 1,030 on 64 cores, and in RISC Zero
   about 50 and 100, extrapolating SP1's line to 4.3 and 11 times its largest proof and RISC
   Zero's to 2.8 and 5.0 times its. The binary settlement's split needs the cursor and the count
   too, and its 50,000 payouts a command are 5 to 14 times the 3,500 to 9,200 payouts SP1 is
   estimated to carry in the same budget at the benchmark's mix, by the same extrapolation. A
   price's close-outs, fills and triggered orders are bounded too, about 24,000 accounts in a crash
   at 100,000 by the line measured here; deferring close-outs past the bound while the price moves
   changes who absorbs the loss, a risk decision of its own, apart from the walks. An activation
   that migrates a set larger than N splits its migration the same way.
4. **Make the witness binary.** A step's cost is mostly decoding the engine's JSON and re-encoding
   each leaf to check it: the emission period close's transition is 4% of its step at 1,000
   accounts. A witness of leaves and paths in a fixed binary form, decoded once, would raise every
   bound above.
5. **Verify the STARK directly across several transactions,** with the hash in contracts of its own:
   about 270 to 550 million gas for RISC Zero's succinct proof, 9 to 18 transactions, and about 1.84
   billion gas for SP1's compressed proof, 58 transactions, 20 million gas of it calldata, estimated
   from measured parts. SP1's proof is 5.7 times the size, so its verifier is estimated at 3 to 7
   times the gas.
6. **Bind the deployment and the command prefix's step in the public statement:** the guest hashes
   the command's entry with SHA-256 and extends the prefix, on SP1's SHA-256 syscall or RISC Zero's
   accelerator, at about the cost of the events' hash the step already takes (2,000 to 35,000 SP1
   cycles for a typical command, 740,000 for the close-out's 36 events).

## Method

### The step a proof covers

The study's guest is the step a dispute's last move proves (`step/`):

1. It reads a witness: the parent root, the command's bytes, the engine's JSON encoding of the
   entries the command may read, and a part of the state tree holding the paths to every leaf of
   those entries and to every leaf the command writes, with each subtree off them given as its leaf
   when it holds one and by its two children's hashes otherwise (`step/src/trie.rs`).
2. It checks that the part's root is the parent root.
3. It decodes the engine, re-encodes every leaf of the entries given, as the engine's own root
   computation encodes them, and checks each against the part.
4. It rebuilds the derived indexes, as a trading server starting from a snapshot does
   (`Engine::rebuild_resting`, `Engine::restore_indexes`).
5. It applies the command with `Engine::apply`.
6. It writes every leaf the command changed into the part and takes its root, the post-state root.
7. It makes public the parent root, the post-state root, the hash of the command's bytes, the hash
   of the events the command emitted, and their count.

One patch, `patches/engine-core-witness.patch`, exposes the leaf writes a root takes as keys and
value hashes, which engine-core keeps private to the crate. `scripts/prepare-core.sh` copies the
source and applies the patch under `build/`. The 1,000- and 4,000-account books and the mass events
were measured on commit `d5cd3f64a`, whose latest protocol version is V109, and the 100,000-account
books, the proofs and the cycles they prove on commit `3d2fdb356`, whose latest is V111.

### Witnesses

Each command is captured from a book of the launch book's shape
(`crates/core/tests/common/launch_book`) just before it applies, with the roots before and after it
(`tests/commands.rs`, `capture/capture.rs`). The witness builder (`src/main.rs`) builds up to three
witnesses from each capture and runs each through the step natively. A witness that gives the
captured post-state root reproduces the transition.

- **Pruned:** the accounts the command changed or names, and the state outside the accounts, every
  market, every pending and held deposit and every pending markout among it, less each credited and
  staking reference that names no kept account.
- **Holders:** the pruned witness with every account holding a position, an order or a binary
  contract in the market the command prices, or in every market for a tick.
- **Full:** the whole state.

The books hold 1,000, 4,000 and 100,000 accounts (`a1k`, `a4k`, `a100k`), each with one command of
each kind a checkpoint interval holds, and the mass-event cases of
`crates/core/tests/mass_events_benchmark.rs` at 1,000 and 4,000 accounts (`m1k`, `m4k`).

### Cycles and proofs

The guests run in each zkVM's executor (`hosts/`, `scripts/execute.sh`), which reports the cycles of
each phase of the step. The SP1 guest is measured on SP1's patch of the `sha3` crate, which runs
every keccak-f permutation the engine takes on SP1's syscall (`guests/sp1-keccak`), and for four
commands without it (`guests/sp1`). Proofs run on the CPU only, one at a time, under a watchdog
(`scripts/measure.py`) that stops a run whose memory, the physical footprint on macOS and the
resident set on Linux (`scripts/footprint.py`), passes a cap, or whose time passes a limit, and
records the wall time, the CPU time of every thread, the peak memory and the load average.
`scripts/capped.sh`, which records the peak memory alone, produced the results of the Apple M5 Pro.
A small guest that runs a loop for as many rounds as its input says (`guests/sp1-loop`,
`guests/risc0-loop`) measures each prover's size of final proof, which is the same for every program
but for its public values, and is the second point of RISC Zero's line.

### Verification gas

The gas of a direct verifier is built up from the proof's measured size and the measured gas of each
operation such a verifier repeats (`gas/`, `analysis/gas.py`): the permutations it takes lie between
one per 64 and one per 32 bytes of RISC Zero's seal, and are one per 32 bytes of SP1's proof, since
it compresses each 32-byte digest in one permutation, and absorbs 64 bytes of opened values in one
at width 24 for RISC Zero and 32 bytes at width 16 for SP1, plus calldata and an estimated 2,000 to
10,000 extension-field multiplications of algebra.

## Limits

- **One host, one proof of each.** The proofs ran on one AMD EPYC 8224P (24 cores, 48 hardware
  threads) beside a staging guest of the trading server and a venue recorder, with a one-minute load
  average of 1.8 at the survey before any work and 10.7 when the first proof started, after the
  builds. Each proof was started with `nice -n 5`. Each step was proved once in SP1, and RISC Zero's
  order once, so a run's variance is not measured. CPU time counts each hardware thread as a CPU,
  which the 24 physical cores do not equal. The 64-core figures are CPU time divided by 64, an upper
  bound on the speed-up, not a measurement.
- **SP1 ran with one worker of each kind.** Its defaults passed 56,000 MiB on the order, so its
  figures are for the settings under [Re-running](#re-running), which kept about 25 hardware threads
  busy and 26,707 to 28,295 MiB. Other settings may change its wall time and memory, and its CPU
  time less.
- **The RISC Zero close-out and the whole state were not proved.** Their times come from the line
  through RISC Zero's two proofs, a loop guest of 4.2 million padded cycles and the order of 119.5
  million. SP1's line passes through two proofs of the step, 25 and 86 million cycles, and is
  unmeasured below and above them.
- **RISC Zero 3.2.0's parameters were not re-read.** The post-quantum table's query counts and
  security levels are from 3.1.0's crates; 3.2.0's release notes list no change to them or to the
  precompiles, and name changes to three circuits and to the receipt's control root.
- **Keccak runs in software on RISC Zero, and secp256k1 recovery and ML-DSA-65 verification in
  software on both.** The precompiles each zkVM offers would lower those figures.
- **The witness is the engine's JSON**, re-encoded leaf by leaf, which is most of a step's cost. A
  binary encoding would cut it; the study did not build one.
- **The 1,000- and 4,000-account books and the mass events predate** the step's check of subtrees
  off a witness's paths and the engine's versions V110 and V111; the commands at 100,000 accounts
  cost 1 to 6 million SP1 and 20 to 60 million RISC Zero cycles more, so the per-account lines
  through those books, and the walks' figures built on them, are the earlier step's and not
  re-measured.
- **The books are synthetic**: the launch book's mix at the scale stated, with one command of each
  kind, not a recorded log of launch flow.
- **The verifier's gas is built up from parts**, with the algebra estimated; no direct STARK
  verifier was written, and nothing was deployed to Arbitrum Sepolia.
- **Option 4's soundness is argued, not proven**: it rests on a property of `engine-core` that the
  captures are consistent with but test thinly (for each case, at most two supersets of the pruned
  witness, the holders witness for prices and ticks and the full witness, give the same root, and
  none tests a family left open) and that each command kind must be shown to keep; and its list of
  what the root must commit rests on a hand audit of how commands read each leaf kind, which a
  mechanical check must replace.

## Re-running

You need macOS on Apple silicon or Linux on x86_64 (`fetch-toolchains.sh` pins the zkVMs' toolchains
and `protoc` for those two and stops on any other platform, which needs its own archives and
checksums), a Rust toolchain, a C compiler, Python 3, and Foundry for the gas parts. The guest
toolchains and `protoc` download at pinned tags, each checked against its SHA-256. The commands run
from the repository root, `<repository>` is its absolute path, and every other `<directory>` is an
absolute path too, since several commands change directory:

```shell
research/zkvm-replay/scripts/fetch-toolchains.sh <toolchains dir>
research/zkvm-replay/scripts/build-guests.sh <toolchains dir> <target dir>
```

Build the hosts in release, SP1's with `PROTOC=<toolchains dir>/protoc/bin/protoc`. On a Mac without
Xcode's Metal compiler, build RISC Zero's with
`PATH=<repository>/research/zkvm-replay/scripts/no-metal:$PATH`. That stand-in compiles empty Metal
kernels, which RISC Zero never loads when it proves on the CPU on macOS. Linux needs no Metal
stand-in.

```shell
(cd research/zkvm-replay/hosts/sp1 && CARGO_TARGET_DIR=<target dir>/host-sp1 cargo build --release --locked)
(cd research/zkvm-replay/hosts/risc0 && CARGO_TARGET_DIR=<target dir>/host-risc0 cargo build --release --locked)
```

Capture the commands, build the witnesses and execute them. A 100,000-account book's capture takes
about 3 GB of disk. Building all its witnesses, the full ones included (the results keep the pruned
ones' records), took 31 minutes on the SEV-SNP host and peaked at 8 GB of memory (`host-snp.txt`)
(11 GB for the pruned ones on a laptop), because the rollover's pruned witness holds nearly every
account:

```shell
cd research/zkvm-replay
ZKREPLAY_ACCOUNTS=1000 CAPTURE_DIR=<captures>/a1k cargo test --test commands -- --ignored --nocapture
MASS_ACCOUNTS=1000 CAPTURE_DIR=<captures>/m1k cargo test --test mass_events -- --ignored --nocapture \
  --test-threads=1 --skip mass_rekey mass_
cargo run --bin zkreplay-witness -- <captures>/a1k <witnesses>/a1k
ZKVMS="sp1-keccak risc0" CAP_MIB=8000 scripts/execute.sh <target dir> <witnesses>/a1k <results>/exec-a1k.jsonl
cp <witnesses>/a1k/witnesses.jsonl <results>/witnesses-a1k.jsonl
```

`execute.sh` refuses an output file that exists, so a re-run writes a fresh one (`APPEND=1` adds
several runs to one file), and `CAP_MIB` runs each execution under the memory cap, recording a
stopped run's reason and peak. The root's work at 100,000 accounts and the books' counts come from:

```shell
ZKREPLAY_ACCOUNTS=100000 cargo test --test commands -- --ignored --nocapture | grep CAPTURED \
  > <results>/root_work_100k.txt                       # without CAPTURE_DIR, so the run times the root
python -I analysis/book_counts.py <captures> a1k a4k > <results>/book-counts.txt
```

The tables come from a results directory, `results/` for the figures here:

```shell
python -I analysis/summary.py <results>     # each case's cycles by book, and the cost of each account
python -I analysis/mass.py <results>        # the mass events
python -I analysis/cycles.py <results> > <results>/cycles.csv
python -I analysis/proving.py <results> proofs-snp-host.jsonl   # the proving tables and estimates
python -I analysis/proving_test.py          # its selection of runs and its line
```

Prove witnesses from the witness root with `scripts/measure.py`, which runs the host program under a
memory cap in MiB and appends one JSON line to a results file: the wall time, the CPU time of every
thread, the peak memory, the load average and the proof's size and cycles (`MEASURE_TIMEOUT_S` stops
a run after that many seconds). SP1's prover starts several workers with buffers that together
passed 56,000 MiB on the 100,000-account order at its defaults, so the SP1 runs here set one worker
of each kind and small buffers, which `results/proofs-snp-host.jsonl` records. A loop guest's
witness is eight bytes, the rounds as a little-endian integer. The commands run in `<witnesses>`,
the directory holding `a100k/`, and `<study>` is `<repository>/research/zkvm-replay`:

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

The zero bytes the gas estimate needs are those of the SP1 proof file, which the host does not
print:
`python3 -I -c "b = open('<proof dir>/sp1-order.proof', 'rb').read(); print(len(b), b.count(0))"`.
The run names matter to `analysis/proving.py`, which reads the zkVM from a name's prefix and, for a
proof that stopped before its host printed, the step from `-order-`.

Measure the gas parts with `forge test -vv` in `gas/`, after `python -I gas/unrolled.py >
gas/test/Unrolled.t.sol` if you change the unrolled permutation, and the direct verifier's gas from
a seal's size with `python -I analysis/gas.py <risc0|sp1> <seal bytes> <zero bytes>`.

# Proving engine-core's commands in a zkVM on CPUs

A replay dispute ends at one command: the two sides agree on the state before it and disagree on the
state after it, and a zero-knowledge proof of that command's step, made on CPUs and checked by a
contract with no pairing wrapper, decides between them. This study builds that step from
`engine-core`'s source for two RISC-V zkVMs, SP1 6.10.0 and RISC Zero 3.1.0, and measures what a
proof costs on CPUs, what the chain pays to check it, and whether a dispute settles while
withdrawals are held.

`engine-core` builds as a guest for both zkVMs with no change to its code, and runs every captured
command's step in both. At 100,000 accounts a typical command's step is 20 to 30 million SP1 cycles
and 73 to 157 million RISC Zero cycles; RISC Zero proved at about 820 cycles per CPU-second here, so
a typical step takes about 35 CPU-hours in RISC Zero, about 1.5 hours on a 24-core host. SP1's CPU
prover needs more than this study's 8 GB memory cap even for an 82 KB program, so its proving time
is not measured. **The step as built does not prove the state's transition:** the state root binds
neither the indexes a command walks nor an account's set of resting orders, so a witness can leave
out a member that changes the result, and the step then proves a false post-state root. Making the
witness complete needs a decision, and the four options and their costs are below. Commands that
walk every holder or account, the rollover, the 10-minute emission period close and the other mass
events, cost about 0.9 million SP1 cycles per account and must be bounded to a few hundred or
thousand accounts a command first. A direct STARK verifier on the EVM costs about 240 to 480 million
gas for RISC Zero's succinct proof, 8 to 16 transactions at Arbitrum's 32 million gas, almost all of
it Poseidon2 hashing.

- [Results](#results)
- [Recommendation](#recommendation)
- [Method](#method)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

Cycles are each zkVM's own unit: SP1 counts RISC-V instructions, RISC Zero counts its circuit's
cycles, which include paging. Every file named below is in `results/`. A **pruned** witness holds
only the accounts a command changes or names; it is the witness a dispute would carry if the root
showed it complete, which today's root does not, as
[What stops a witness leaving out a member](#what-stops-a-witness-leaving-out-a-member) shows.

### Cycles per command at 100,000 accounts

One command of each kind a checkpoint interval holds, on the launch book at 100,000 accounts, with
its pruned witness (`exec-a100k.jsonl`):

| Command | Events | Witness | SP1, keccak on its syscall | of which the transition | RISC Zero, keccak in software | RISC Zero segments of 2^20 |
| --- | --- | --- | --- | --- | --- | --- |
| Market order opening a position | 2 | 126 KB | 23.3M | 3.5M | 89.2M | 93 |
| Market order adding to an account in every market | 2 | 182 KB | 30.3M | 3.9M | 156.9M | 161 |
| Limit order that rests | 1 | 123 KB | 22.9M | 3.4M | 86.8M | 90 |
| Cancel | 1 | 122 KB | 21.2M | 1.8M | 81.2M | 85 |
| Deposit | 1 | 124 KB | 21.4M | 1.8M | 82.5M | 86 |
| Withdrawal | 3 | 123 KB | 22.8M | 3.2M | 87.0M | 91 |
| Price that moves nothing | 0 | 121 KB | 19.7M | 0.5M | 74.2M | 77 |
| Price closing out an account in every market | 36 | 180 KB | 84.2M | 57.1M | 341.7M | 357 |
| Signed admin command (benchmark rates) | 22 | 128 KB | 41.6M | 22.4M | 110.5M | 114 |
| Tick with nothing due | 0 | 119 KB | 19.6M | 0.5M | 73.1M | 76 |

A step costs 19 to 20 million SP1 cycles before the command does anything: decoding the engine's
JSON for the state outside the accounts (7.0M), re-encoding and checking each leaf given (4.8M),
writing the leaves the command changes (4.6M), and the two roots (1.5M). The transition itself is
0.5M for a quiet price, 1.8M to 3.5M for a signed request with its secp256k1 recovery, 22.4M for the
signed admin command with its ECDSA and ML-DSA-65 checks, and 57M to close out an account holding
every market. The same commands at 1,000 accounts cost about 1 million cycles less in SP1 and 9
million less in RISC Zero, whose software keccak makes the paths' seven extra levels cost more.
SP1's keccak syscall halves a typical step: a cancel at 1,000 accounts is 38.4M cycles with keccak
in software and 20.3M on the syscall (`exec-sp1.jsonl`).

A checkpoint interval at launch flow, about 100,000 commands over about 19 minutes at the 87
commands a second `ops/runbooks/sev-snp-host.md` projects, is about three quarters prices and a
quarter trading commands (the runbook's ten-times flow has ten times the trading and three times the
commands). Every ten minutes it also holds an emission period close, and once a day the rollover and
the staking epoch's close. These are the costliest commands it holds, as
[Commands whose work grows with state](#commands-whose-work-grows-with-state) shows.

The rollover at 100,000 accounts charges every position, so its pruned witness is the whole state,
414 MB. SP1's executor passed 9.2 GB executing it and was stopped by the cap. RISC Zero's guest ran
out of memory on it after 35 minutes: its default allocator never frees, and the 3 GiB guest memory
did not hold the decoded state (RISC Zero's reclaiming allocator, which costs extra cycles, was not
tried).

### The whole state

A full witness costs about 0.91 million SP1 cycles and 4.5 million RISC Zero cycles per account,
almost all of it the witness check. At 1,000 accounts a cancel's full witness is 901M SP1 cycles, of
which 517M re-encode and hash the leaves, 216M decode the JSON, 110M rebuild the indexes and 1.7M
apply the command (`exec-a1k.jsonl`, `exec-a4k.jsonl`):

| Book | SP1, keccak on its syscall | RISC Zero, keccak in software |
| --- | --- | --- |
| 1,000 accounts, 11 commands | 0.90 to 0.96 billion | 4.58 to 4.80 billion |
| 4,000 accounts | 3.64 to 3.74 billion | 18.05 billion (a cancel and a quiet price) |
| Each account | 0.91 million | 4.48 million |
| 100,000 accounts, by the line through them | about 91 billion | about 450 billion |

Every command costs about the same with the whole state, since checking the state is nearly all of
it.

### Proving time and memory on CPUs

Proofs ran on the CPU alone, one at a time, under the 8 GB cap, on an Apple M5 Pro (15 cores, 24 GB)
shared with other builds at load averages of 13 to 28 (`proofs.jsonl`):

| zkVM and proof | Program and input | Cycles | Wall time | CPU time | Peak memory | Result |
| --- | --- | --- | --- | --- | --- | --- |
| SP1 6.10.0, compressed | the step, an order at 100,000 accounts | 23.3M | | | over 8 GB within 20 s | stopped; also with every worker count at 1, shards of 2^26 elements and a 2-slot trace ring |
| SP1 6.10.0, compressed | `guests/sp1-loop`, 82 KB, 100,000 rounds | 1.6M | | | over 8 GB within 15 s | stopped |
| RISC Zero 3.1.0, succinct, 2^20-cycle segments | the step, an order at 100,000 accounts | 89.2M | | | over 8 GB within 44 s | stopped |
| RISC Zero 3.1.0, succinct, 2^18-cycle segments | the step, an order at 100,000 accounts | 89.2M | over 1 h 47 min | over 15.7 h | 2.7 GB | stopped still proving segments, to free the machine |
| RISC Zero 3.1.0, succinct, 2^18-cycle segments | `guests/risc0-loop`, 100,000 rounds | 3.70M (4.26M with padding, 17 segments) | 11 min 32 s | 87 min | 2.5 GB | a 222,668-byte succinct receipt |

SP1's documentation asks for 16 GB or more for core and compressed proofs, and its prover passed the
cap in its first seconds for both programs tried, so no SP1 proof fits this machine's budget. RISC
Zero proved 816 cycles per CPU-second, padding included, with the work spread over about 7.5 cores.
At that rate, counting padding as the loop's 15%:

| Step | RISC Zero cycles | CPU time | This laptop, as loaded | 24-core SEV-SNP host class | 64-core cloud instance |
| --- | --- | --- | --- | --- | --- |
| A typical command (an order) | 89.2M | 35 h | 4.6 h | 1.5 h | 33 min |
| The costliest ordinary command measured (the close-out of an account holding every market) | 341.7M | 134 h | 17.7 h | 5.6 h | 2.1 h |
| The whole state at 100,000 accounts | about 450 billion | about 176,000 h | | about 7,300 h | about 2,700 h |

The last two columns divide the CPU time by the cores, as if a core there did a core's work here and
the prover kept every core busy; neither was measured. RISC Zero proves its segments one after
another, each across the cores, so the speed-up on many cores is an upper bound.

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
cost what an ordinary command does. At RISC Zero's measured rate a 64-core instance proves about 1
billion RISC Zero cycles in 6 hours, about 200 accounts of these walks at 4.5 to 4.8 million RISC
Zero cycles each; if SP1 proved its cycles at the same rate, about 1,000 accounts at 0.9 million SP1
cycles each. Each walk needs a bound to that many accounts a command first, each a protocol version
as the senior notes' epochs (`MAX_NOTE_EPOCHS_PER_COMMAND`, 4) and the binary payouts
(`MAX_BINARY_PAYOUTS_PER_COMMAND`, 50,000) are bounded: the walk split across the `Tick`s after it,
in account order, with the state carrying where it stopped. A binary payout costs less, 0.38 million
SP1 and 1.5 million RISC Zero cycles a holder, so the same budget carries about 650 to 2,600 of
them; the binary payouts' bound of 50,000 is 20 to 80 times that. The holders witness of a capture
or a close that runs on a `Tick` carries every market's holders, more accounts than the command
reads, so those rows overstate what a witness of its reads would cost.

### What stops a witness leaving out a member

The step checks that every leaf of every entry it is given is a leaf of the parent root, so a
witness cannot carry a false entry. It cannot tell that an entry is missing. The state root commits
each entry, but not the sets a command walks:

- each market's holders and trigger books, the take-profit, stop-loss and trailing-stop books
  (`hot_indexes/`), the close-out index's keys (`closeout_index/`) and each market's resting-order
  index (`MarketState::resting`), all rebuilt from the accounts and never encoded;
- an account's resting orders: each order is a leaf keyed by its order id alone, and the account's
  leaf counts its positions and binary holdings (`AccountLeaf::open_positions`) but not its orders.

A price that should close out an account, fill an order or fire a stop does none of it when the
witness leaves that account or order out, and the step proves the post-state root of the entries it
was given. The captures show it. A witness of the accounts a command changes or names passes every
check of the step, yet for the dividend's capture, the split's capture and the staking epoch's close
it gives another post-state root, because those commands read accounts they leave unchanged. Where
the root commits an aggregate over the entries, the step catches the gap: the senior notes' epoch
accrual refused that witness, since a leaf summed over the holders did not match. Binding the
command's events to the log's prefix, as the dispute's statement does, catches an omission that
changes the events (the staking epoch close's pruned witness emits 1 event instead of 101) but not
one that changes only the state (the dividend capture's 7 events are the same either way).

Even the full witness is complete only if the step also checks that every leaf of its part is a leaf
of an entry given; the study's step checks only that every leaf given is in the part.

### Options for a complete witness

| Option | Protocol change | A step's proof at 100,000 accounts | Other cost |
| --- | --- | --- | --- |
| 1. The whole state in one proof | none | about 91 billion SP1 cycles or 450 billion RISC Zero cycles | executing it passed 9.2 GB in SP1's executor and overflowed RISC Zero's guest memory; proving it in RISC Zero takes about 176,000 CPU-hours |
| 2. Commit the derived sets to the root in key order, so a witness proves a range complete | a version per set: the close-out keys, the trigger, level and trail books, the holders, and each account's orders | the pruned witness's 20 to 84 million SP1 cycles, plus two paths per range | the book's about 452,000 positions and 858,000 resting orders add about 2.2 million leaves to today's 2.59 million (two ends of each position's close-out key, a holder per position, a trigger per order); a rollover re-keys every position, about 0.9 million leaf writes beside its 100,000, so its root work grows from 0.78 s to about 8 s at the 7.8 µs a leaf measured here (`root_work_100k.txt`); the index's keying rules and its keying allowance's queue become protocol |
| 3. Bisect into the zkVM's execution: RISC Zero proves each segment from a Merkle root of the guest's memory to the next, so the game narrows a disagreement over the full-state step to one segment | none | one 2^20-cycle segment, about 21 CPU-minutes at the rate above | each side executes the full-state guest, about 450 billion RISC Zero cycles, about 63 minutes at the 118 million cycles a second its executor ran here; about 19 more halvings, up to 19 more hours at 30-minute moves; RISC Zero 3.2.0 or later; the state must fit RISC Zero's 3 GiB guest memory, which the 100,000-account state overflowed with the default allocator |
| 4. A witness from each side: each posts the accounts it says the command reads, at most N, and the step proves their union | one version: a count of resting orders in each account's leaf | the pruned witness plus up to N accounts, about 0.9 million SP1 cycles each | one more move in the game; sound only while an account outside a command's reads never changes its result |

Option 4 decides by the union: the honest side lists every account the command reads, which it finds
by replaying natively, and adding genuine accounts to that list cannot change the step's result, so
the side whose claimed root equals the union's proven root wins. That rests on the property the
close-out index already relies on, which its test oracle checks: whether an account is closed out,
filled or fired depends on its own entries and the committed market state, never on whether another
account is present. A command that walks every account or holder reads all of them, so its honest
list is the whole set, and it needs a bound to fit N. Each account's own leaves must also be pinned:
its positions are counted, its levels, open times and binary holdings are keyed by account and
market, its withdrawal approvals by its withdrawal nonce, and only its orders, keyed by a global
order id, need the count.

### Building engine-core as a guest

`engine-core` builds for both zkVMs' targets from this repository's source with no change to its
code: SP1's `riscv64im-succinct-zkvm-elf` and RISC Zero's `riscv32im-risc0-zkvm-elf`, each with the
zkVM's own Rust toolchain (`scripts/build-guests.sh`, about three minutes a guest). Both targets
have `std`, so `serde_json`, `alloy-primitives`, `k256`'s secp256k1 recovery for EIP-712 requests
and the `ml-dsa` 0.1.2 verifier for the operator's hybrid admin signatures compile as they do for
the trading server. The build sets what each zkVM's SDK sets: atomics lowered to plain loads and
stores, `panic = abort`, and getrandom's custom backend, which the engine never calls. The guest
keeps the trading server's overflow checks. The guest ELFs are 9.6 MB (SP1) and 8.1 MB (RISC Zero).
Every witness runs to completion in both guests. The hosts record the output's first word, the
parent root; the same step run natively gives the captured post-state root for every witness but the
pruned ones the completeness section names.

The one patch exposes, read-only, the leaf writes a root computation takes; it changes no transition
and no root. The precompiles each zkVM offers for what the engine hashes and checks:

| Operation in the engine | SP1 6.10.0 | RISC Zero 3.1.0 | Used here |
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
| A Poseidon2 permutation, width 16, in Solidity with memory arrays | 150,143 |
| A Poseidon2 permutation, width 16, looped in assembly (BabyBear / KoalaBear) | 92,767 / 110,448 |
| A Poseidon2 permutation fully unrolled in assembly: BabyBear width 16, BabyBear width 24 (RISC Zero's), KoalaBear width 16 (SP1's) | 36,491; 67,308; 39,601 |

An unrolled permutation is about 25 KB of bytecode, the size limit of one contract under EIP-170
(24,576 bytes): three of them compile to 75.8 KB. A verifier that unrolls its hash keeps it in a
contract of its own.

RISC Zero's succinct receipt has the same size for every program, so the loop guest's measures the
step's (`proofs.jsonl`); `analysis/gas.py` builds the verifier's gas from it:

| Proof | Seal | Calldata | Poseidon2 permutations | Gas, unrolled hash | Transactions at Arbitrum's 32 million gas |
| --- | --- | --- | --- | --- | --- |
| RISC Zero 3.1.0 succinct | 222,668 bytes | 3.5 million gas | 3,479 to 6,958 | 240 to 483 million | 8 to 16 |
| SP1 6.10.0 compressed | not measured | | | | |

A direct verifier of either proof does not fit one Arbitrum transaction, so it splits the check: one
transaction draws the Fiat-Shamir challenges and stores them, and the others each check a share of
the queries' paths against them. SP1's compressed proof opens 124 queries to RISC Zero's 50, with a
permutation at 59% of RISC Zero's gas; its size, which sets its gas, needs a machine with at least
16 GB to measure. Arbitrum caps a block's execution gas at 32 million, so no transaction can use
more; the calldata's price on the parent chain comes on top.

### Post-quantum security

Both proofs are STARKs whose only cryptographic assumption is the hash, Poseidon2 over a 31-bit
field, modelled as a random oracle. No discrete logarithm or pairing appears unless a SNARK wrapper
is added, which the design rules out, so Shor's algorithm breaks neither. A quantum adversary
searching the Fiat-Shamir transcript for a lucky set of queries gains Grover's square-root speed-up:
the known bound for such arguments in the quantum random oracle model (Chiesa, Manohar and Spooner,
2019) loses up to half the bits of query soundness, the same factor symmetric keys lose.

| | SP1 6.10.0 compressed | RISC Zero 3.1.0 succinct |
| --- | --- | --- |
| Hash | Poseidon2 over KoalaBear, width 16 | Poseidon2 over BabyBear, width 24 |
| Commitment | basefold over multilinear polynomials, rate 1/4 | FRI, rate 1/4, folding by 16 |
| Queries and grinding | 124 queries and 16 bits of proof of work | 50 queries, no grinding |
| Classical security claimed | 100 bits, with the query count chosen for the unique-decoding regime, which has a proof (`sp1-primitives`'s `fri_params`) | 97 bits, conjectured under the ethSTARK toy-problem conjecture, at 2^20-cycle segments (`risc0_zkp::QUERIES`) |
| Against a quantum adversary, by the halving bound | about 50 bits | about 48 bits, conjectured |

Doubling the queries restores about 100 bits against a quantum adversary, at about twice the proof
size and verification gas. Both pin the counts as constants in their crates, so a change means
forking the prover and its recursion circuits.

### Soundness record

Both zkVMs have had bugs that let a prover make a proof of a false statement, each fixed in a
release. From each project's GitHub security advisories:

| zkVM | Published | Severity | What a prover could do | Fixed in |
| --- | --- | --- | --- | --- |
| RISC Zero | 2026-12-15 | Critical | forge composite, succinct and Groth16 receipts for any image, journal and exit code, through three under-constrained circuits (rv32im paging, recursion, Groth16 range checks): [GHSA-2hwm-f3w3-mqh4](https://github.com/risc0/risc0/security/advisories/GHSA-2hwm-f3w3-mqh4) | 3.2.0; **3.1.0, the version measured here, is affected** |
| RISC Zero | 2026-11-11 | Critical | have the Groth16 verifier accept a chosen invalid claim (GHSA-g6qg-9j8p-7j87) | |
| RISC Zero | 2025-10-01 | Critical | break guest memory safety through `sys_read` (GHSA-jqq4-c7wq-36h7) | |
| RISC Zero | 2025-06-18 | Critical | an under-constrained zkVM circuit (GHSA-g3qg-6746-3mg9) | |
| RISC Zero | 2025-08-04, 2024-09-25 | Moderate, High | under-constrained division; multi-step instruction modes | |
| SP1 | 2026-10-11 | High | have the native Rust verifier accept core and compressed proofs whose tensors' declared and stored lengths differ: [GHSA-p7v2-jjv3-8p8f](https://github.com/succinctlabs/sp1/security/advisories/GHSA-p7v2-jjv3-8p8f) | 6.8.1 |
| SP1 | 2026-04-11 | High | build a recursive proof from a shard proof the native verifier rejects (GHSA-63x8-x938-vx33, CVE-2026-40323) | 6.1.0 |
| SP1 | 2024-10-28 to 2025-06-03 | High (3), Moderate (1) | BabyBear range checks; cumulative sum observation; missing verifier checks and Fiat-Shamir observations; Plonky3 and verifier checks | earlier versions |

SP1's repository lists audits by Cantina, Code4rena, KALOS, rkm0959, Veridise and Zellic, among them
a Zellic audit of SP1 Hypercube, the proof system of version 6, and the Ethereum Foundation and
Nethermind report a Lean verification of its RISC-V chips. RISC Zero's lists audits of its zkVM by
Hexens (2023) and Veridise (2024), of its circuits and Groth16 wrapper by Hexens, and of its keccak
and bigint precompiles by Veridise. Both run bug bounties, which found the two most recent SP1 bugs.

### The hold a dispute needs

A challenge must open within the checkpoint's 60-minute window, and once open it holds that
checkpoint and every later one until it resolves. A watcher replays a 100,000-command interval in
about 16 seconds at the 6,300 commands a second the runbooks' recorded replay ran, so detection fits
the window. With anyone able to defend and 30-minute moves, bisecting 100,000 commands takes about
17 halvings, at most about 17 hours, and the step's proof then has its 6-hour budget:

| | Bisection | Step's proof (RISC Zero, 24-core host) | Hold |
| --- | --- | --- | --- |
| A typical command | up to 17 h | about 1.5 h | about 19 h |
| The costliest ordinary command measured | up to 17 h | about 5.6 h | about 23 h |
| A mass event at 100,000 accounts | up to 17 h | far past 6 h until bounded | unbounded until bounded |
| Option 3's segment game | up to 36 h | one segment, about 21 CPU-minutes | about 36 h |
| Option 4's extra move | up to 17.5 h | as the first rows | about 20 to 24 h |

Withdrawals and claims proven against the held checkpoint or a later one wait that long; older
checkpoints stay payable, and what is paid against checkpoints younger than a day is capped, so a
dispute of about a day settles before the cap lapses.

## Recommendation

For the replay dispute's build, which waits on this study:

1. **Decide how the step's witness is made complete; this is the owner's decision.** As built, the
   step proves the transition of the entries it is given, and a liar could prove a false root by
   leaving out an account or an order. The study recommends option 4, a witness from each side whose
   union the step proves: it needs one protocol version (an order count in each account's leaf),
   keeps today's root and indexes, and keeps a step at the pruned witness's cost plus the other
   side's list. Its soundness rests on the property that an account the command does not read never
   changes its result; the build must argue it for every command kind and keep a differential test,
   the union of a pruned witness with random genuine accounts giving the same root, for each. Option
   2 gives the same proof size on a structural guarantee, at the cost of about 2.2 million more
   leaves, a protocol version per derived set and about ten times the rollover's root work; it is
   the choice if a property of the engine's code is not an acceptable basis for a soundness
   argument. Options 1 and 3 do not work at 100,000 accounts: option 1 needs about 176,000 CPU-hours
   a proof in RISC Zero, and option 3 adds up to 19 hours to the hold and ties the game to RISC
   Zero's segment format and its 3 GiB guest memory.
2. **Measure SP1's CPU proving time on a machine with at least 16 GB before choosing the zkVM, and
   choose SP1 unless it proves slower per cycle than RISC Zero.** SP1 runs the engine in a quarter
   to a fifth of RISC Zero's cycles here (its keccak syscall and 64-bit registers), claims 100 bits
   of security in the proven regime against RISC Zero's 97 conjectured, gives the guest a 48-bit
   address space against RISC Zero's 3 GiB, which the 100,000-account state overflowed, and fixed
   its latest bugs in releases before the one measured, while RISC Zero 3.1.0 is affected by a
   critical forged-receipt bug published this week. The SEV-SNP test host, the operator's host class
   with 93 GiB, can run the same `prove` command; running it there needs the owner's approval. RISC
   Zero 3.2.0 is the fallback: a typical step proves in about 1.5 hours on that host class at the
   rate measured here.
3. **Bound the commands whose work grows with state first**, each a protocol version as the notes'
   epochs and the binary payouts are bounded, from the list under
   [Commands whose work grows with state](#commands-whose-work-grows-with-state). The emission
   period close comes first: it runs every ten minutes over the accounts with a result in the
   period. At RISC Zero's measured rate a 64-core instance proves about 200 accounts in 6 hours; SP1
   needs about a fifth of the cycles per account, so at the same rate per cycle it carries about
   1,000. The binary settlement's 50,000 payouts a command are far above either.
4. **Make the witness binary.** A step's cost is mostly decoding the engine's JSON and re-encoding
   each leaf to check it: the emission period close's transition is 4% of its step at 1,000
   accounts. A witness of leaves and paths in a fixed binary form, decoded once, would raise every
   bound above.
5. **Verify the STARK directly across 8 to 16 transactions,** the hash unrolled in a contract of its
   own: about 240 to 480 million gas for RISC Zero's succinct proof. Size SP1's once its proof is
   measured.
6. **Bind the deployment and the command prefix's step in the public statement:** the guest hashes
   the command's entry with SHA-256 and extends the prefix, on SP1's SHA-256 syscall or RISC Zero's
   accelerator, at about the cost of the events' hash the step already takes (11,000 to 63,000 SP1
   cycles).

## Method

### The step a proof covers

The study's guest is the step a dispute's last move proves (`step/`):

1. It reads a witness: the parent root, the command's bytes, the engine's JSON encoding of the
   entries the command may read, and a part of the state tree holding the paths to every leaf of
   those entries and to every leaf the command writes, with the hash of each subtree off them
   (`step/src/trie.rs`).
2. It checks that the part's root is the parent root.
3. It decodes the engine, re-encodes every leaf of the entries given, as the engine's own root
   computation encodes them, and checks each against the part.
4. It rebuilds the derived indexes, as a trading server starting from a snapshot does
   (`Engine::rebuild_resting`, `Engine::restore_indexes`).
5. It applies the command with `Engine::apply`.
6. It writes every leaf the command changed into the part and takes its root, the post-state root.
7. It makes public the parent root, the post-state root, the hash of the command's bytes, and the
   hash of the events the command emitted.

One patch, `patches/engine-core-witness.patch`, exposes the leaf writes a root takes as keys and
value hashes, which engine-core keeps private to the crate. `scripts/prepare-core.sh` copies the
source and applies the patch under `build/`. Everything here was measured on commit `d5cd3f64a`,
whose latest protocol version is V109.

### Witnesses

Each command is captured from a book of the launch book's shape
(`crates/core/tests/common/launch_book`) just before it applies, with the roots before and after it
(`tests/commands.rs`, `capture/capture.rs`). The witness builder (`src/main.rs`) builds up to three
witnesses from each capture and runs each through the step natively. A witness that gives the
captured post-state root reproduces the transition.

- **Pruned:** the state outside the accounts, every market, every pending and held deposit, every
  pending markout, and the accounts the command changed or names.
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
(`scripts/capped.sh`) that stops a run whose memory, the physical footprint on macOS
(`scripts/footprint.py`), passes a cap. Where the step did not fit the cap, a small guest that runs
a loop for as many rounds as its input says (`guests/sp1-loop`, `guests/risc0-loop`) measures each
prover's rate and the size of its final proof, which is the same for every program.

### Verification gas

The gas of a direct verifier is built up from the proof's measured size and the measured gas of each
operation such a verifier repeats (`gas/`, `analysis/gas.py`): the permutations it takes lie between
one per 64 and one per 32 bytes of RISC Zero's seal, since it compresses each 32-byte digest in one
permutation and absorbs 64 bytes of opened values in one, plus calldata and an estimated 2,000 to
10,000 extension-field multiplications of algebra.

## Limits

- **One machine, shared.** Every figure comes from one Apple M5 Pro laptop (5 performance and 10
  efficiency cores, 24 GB) that other builds shared, at load averages of 11 to 28. The proving times
  for the SEV-SNP host class (an AMD EPYC 8224P, 24 cores) and for a cloud instance are CPU time
  divided by cores, not measurements.
- **An 8 GB memory cap.** Runs were stopped at 8 GB of physical footprint. SP1 6.10.0's prover,
  whose documentation asks for 16 GB or more, proved nothing here, so SP1's proving time and its
  compressed proof's size are not measured, and the full state at 100,000 accounts was not executed
  in SP1.
- **RISC Zero 3.1.0 is affected by a published critical soundness bug** fixed in 3.2.0. Its cycles
  and times stand for 3.2.0's to the extent the fix leaves the circuits' size unchanged, which the
  study did not check.
- **Keccak runs in software on RISC Zero, and secp256k1 recovery and ML-DSA-65 verification in
  software on both.** The precompiles each zkVM offers would lower those figures.
- **The witness is the engine's JSON**, re-encoded leaf by leaf, which is most of a step's cost. A
  binary encoding would cut it; the study did not build one.
- **The books are synthetic**: the launch book's mix at the scale stated, with one command of each
  kind, not a recorded log of launch flow.
- **The verifier's gas is built up from parts**, with the algebra estimated; no direct STARK
  verifier was written, and nothing was deployed to Arbitrum Sepolia.
- **Option 4's soundness is argued, not proven**: it rests on a property of `engine-core` that the
  captured commands satisfy (every holders and full witness, each a superset of the pruned one,
  gives the same root) but that each command kind must be shown to keep.

## Re-running

You need macOS or Linux on arm64 or x86_64, a Rust toolchain, Python 3, and Foundry for the gas
parts. The guest toolchains and `protoc` download at pinned tags, each checked against its SHA-256:

```shell
research/zkvm-replay/scripts/fetch-toolchains.sh <toolchains dir>
research/zkvm-replay/scripts/build-guests.sh <toolchains dir> <target dir>
```

Build the hosts in release, SP1's with `PROTOC=<toolchains dir>/protoc/bin/protoc`. On a Mac without
Xcode's Metal compiler, build RISC Zero's with `PATH=research/zkvm-replay/scripts/no-metal:$PATH`.
That stand-in compiles empty Metal kernels, which RISC Zero 3.1.0 never loads, since it proves on
the CPU on macOS.

```shell
cd research/zkvm-replay/hosts/sp1 && CARGO_TARGET_DIR=<target dir>/host-sp1 cargo build --release --locked
cd research/zkvm-replay/hosts/risc0 && CARGO_TARGET_DIR=<target dir>/host-risc0 cargo build --release --locked
```

Capture the commands, build the witnesses and execute them. A 100,000-account book's capture takes
about 3 GB of disk, and building its pruned witnesses peaked at 11 GB of memory, because the
rollover's pruned witness is the whole state:

```shell
cd research/zkvm-replay
ZKREPLAY_ACCOUNTS=1000 CAPTURE_DIR=<captures>/a1k cargo test --test commands -- --ignored --nocapture
MASS_ACCOUNTS=1000 CAPTURE_DIR=<captures>/m1k cargo test --test mass_events -- --ignored --nocapture \
  --test-threads=1 --skip mass_rekey mass_
cargo run --bin zkreplay-witness -- <captures>/a1k <witnesses>/a1k
ZKVMS="sp1-keccak risc0" scripts/execute.sh <target dir> <witnesses>/a1k results/exec-a1k.jsonl
cp <witnesses>/a1k/witnesses.jsonl results/witnesses-a1k.jsonl
```

The tables come from the results directory:

```shell
python -I analysis/summary.py results     # each case's cycles by book, and the cost of each account
python -I analysis/mass.py results        # the mass events
python -I analysis/cycles.py results > results/cycles.csv
```

Prove one witness from the witness root under a memory cap in MiB. For a loop guest, the witness is
eight bytes, the rounds as a little-endian integer:

```shell
scripts/capped.sh 8000 <target dir>/host-sp1/release/zkreplay-host-sp1 prove \
  <target dir>/sp1-keccak/riscv64im-succinct-zkvm-elf/release/zkreplay-guest-sp1-keccak \
  a100k/order_open.pruned.bin compressed <proof>
scripts/capped.sh 8000 <target dir>/host-risc0/release/zkreplay-host-risc0 prove \
  <target dir>/risc0/riscv32im-risc0-zkvm-elf/release/zkreplay-guest-risc0 \
  a100k/order_open.pruned.bin succinct poseidon2 18 <receipt>
```

Measure the gas parts with `forge test -vv` in `gas/`, after `python -I gas/unrolled.py >
gas/test/Unrolled.t.sol` if you change the unrolled permutation, and the direct verifier's gas from
a seal's size with `python -I analysis/gas.py <risc0|sp1> <seal bytes> <zero bytes>`.

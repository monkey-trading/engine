# Watcher calibration

This study sets the values the paid watchers leave to evidence (#1664): the challenge window and the cap on what is
paid against young checkpoints (#1668), each asset class's price tolerance (#1676), the challenge bonds (#1675), the
self-bond that slashed-collateral rewards need (#1674) and the staker vote's rules (#1677). Its proposal is in
[`results/proposal.toml`](results/proposal.toml).

- **The window and the cap.** With two independent watchers, each reading and posting through three chain providers,
  a false checkpoint went unchallenged for its window in one of 2,000,000 simulated attacks, when Arbitrum's
  sequencer stopped in the seconds after the post. That holds from a 10-minute window up, so the 60-minute window
  stands. One watcher misses 0.12% of attacks at 60 minutes, and two watchers on one shared provider miss 24% of
  attacks timed to that provider's outage: the watchers' independence matters far more than the window's length. The
  interim cap of 10% of the vault's USDC a day would hold 64% of honest withdrawal dollars for a day on the reference
  venue's days; 33% holds 15%. The study proposes 33%.
- **Price tolerances.** A per-quote tolerance cannot bound what a signer writing its own quotes takes. At the
  interim 25 bps on crypto it skims $43.9M a day from client fills at launch flow, and at 1 bp still $1.76M. An
  hourly test of the index at clients' fills against the venues' published trades catches a skew far smaller than
  any per-quote tolerance; the study proposes it beside the per-quote rule. The recording behind the per-quote
  values runs until 2026-12-21; [Price tolerances](#price-tolerances) says how much of it the tables rest on.
- **Bonds.** A price challenge of an honest checkpoint holds withdrawals for its 24-hour vote and costs the house
  $76k to $609k of distributions at a tenth of its flow lost, against an interim bond of $25k. The study proposes
  $100k for price, $50k for replay and $5,000 for availability, doubling after each loss to at most 8 times, half of
  an inconclusive challenge's bond forfeited. Then $1M of lost bonds holds withdrawals for 93 hours and $10M for 449.
- **Rewards.** Paid only from collateral slashed in the dispute, a watcher of every class, at $10,550 a year, breaks
  even at a reward of $31,650 a fault if one provable fault a year is raced by three watchers, and never if faults
  never happen. The first operator has no self-bond, so the operator funds the launch's watchers: two independent of
  it, beside its own, for about $32,000 a year.
- **The vote.** At launch the owner's stake decides it. With the owner holding more than half the stake and voting
  every challenge, no amount of bought or bribed stake keeps a false checkpoint. Without it, the stake must be worth
  $300M to $500M before corruption costs more than the launch vault, if stakers internalise MONKEY's fall, and tens of
  billions if they do not. A vote whose honest turnout misses the 20% quorum keeps a false checkpoint for nothing,
  and a two-thirds majority halves the weight that keeps one: the simple majority stands.

Rates are in basis points, abbreviated to bps; one basis point is one hundredth of one percent.

- [Results](#results)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

[`results/report.md`](results/report.md) holds every table, and the figures below come from it or the CSV and JSON
files beside it. Launch flow is the cap calibration's client flow (`model/flow.py`), and 10x ten times it. The launch
vault holds $75.9M of USDC: the $30.5M liquidity floor and $45.4M of client balances, the USDC the cap calibration's
reference venue held at the flow that study carries over; at 10x it holds $484M.

### Chain limits and costs

Measured on Arbitrum Sepolia on 2026-12-14 by publishing real log entries through a probe contract that extends the
command prefix as the trading server does (`chain/`), each publication's prefix checked against the one computed off
chain, and priced at Arbitrum One's prices read the same hour:

- **Transaction size.** The sequencer included a transaction carrying 94,884 bytes of calldata and silently dropped
  ones of 95,972, 99,780 and 109,572 bytes: the node accepted each and none was ever included. A publication
  transaction carries at most about 94 KB.
- **Gas.** A transaction's gas limit is 32 million and the chain sustains 7 million gas a second. Publishing costs
  17.8 gas a byte of calldata to execute, with 20,877 gas a transaction, and Arbitrum One charges a further 0.86 gas
  a byte, and 2,515 a transaction, for posting the data to Ethereum at the day's Ethereum base fee estimate of 0.006
  gwei. A fresh storage slot costs 22,450 gas.

| What | Transactions | Gas | At today's prices | At 100 times them |
|---|---|---|---|---|
| A range of 1,000 commands of 800 bytes | 10 | 16.6M | $0.48 | $48 |
| A range of 1 MB | 12 | 20.8M | $0.60 | $60 |
| A 20-minute checkpoint interval at launch flow | 969 | 1.74B | $50 | $5,002 |
| A 20-minute interval at 10x flow | 2,928 | 5.24B | $151 | $15,120 |
| Checkpoint v2, ECDSA | 1 | 165k | $0.005 | $0.47 |
| Checkpoint v3, hybrid (ECDSA and ML-DSA-65) | 1 | 1.99M | $0.06 | $5.74 |

Prices are at Arbitrum One's base fee of 0.02 gwei and ETH at $1,441. A whole interval takes 248 seconds of the
whole chain's sustained capacity at launch flow and 749 seconds at 10x, so publishing whole intervals is not
practical: #1666's points through the interval, which make a challenged range 1,000 commands or 1 MB, are. The
publication's gas, under a dollar a range at today's prices, is no floor that matters for the bonds. A v3 checkpoint
adds four storage slots to v2's post; the ML-DSA-65 check of #1634 is 84% of its gas.

### The window and the cap

The Monte Carlo (`model/window.py`) races each attack against every watcher's first moment of seeing the chain and
posting to it. Its chance that no challenge lands within the window, at launch flow, for a proof or replay fault:

| Watchers | Timing | 10 min | 30 min | 60 min | 120 min | 240 min |
|---|---|---|---|---|---|---|
| 2, three providers each | random | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 |
| 2, three providers each | at a provider's outage | 0 | 0 | 0 | 0 | 0 |
| 3, three providers each | either | 0 | 0 | 0 | 0 | 0 |
| 1, three providers | random | 0.15% | 0.14% | 0.12% | 0.10% | 0.06% |
| 2, a provider each | at a provider's outage | 0.18% | 0.09% | 0.03% | 0.01% | 0 |
| 2, one shared provider | at its outage | 87.2% | 50.4% | 24.4% | 8.3% | 1.8% |

- **Two independent watchers make the window's length nearly irrelevant.** Their misses come only from a sequencer
  outage that starts in the seconds after the false checkpoint posts and outlasts the window; 60 minutes outlasts
  Arbitrum's shortest recorded outage. An availability fault, which waits 5 minutes for the range to be served, misses
  6.5e-06 at 60 minutes.
- **A watcher's independence is what counts.** Watchers that share one chain provider are blind together while it
  is down, and an attacker that reads the provider's status page posts as its outage starts. Each watcher failing
  over across three providers removes that. The same holds for hosting.
- **The replay never limits detection.** At launch scale the replay ran at 25,091 commands a second on launch
  flow's log and 14,577 on ten times it, against the log's 87 and 263: a watcher back from an hour's outage catches
  up in 13 seconds at launch flow and 66 at 10x. At a fifth of those rates the results do not change.
- **The cap bounds the take only if every watcher misses.** With two watchers on three providers each, the mean take
  per attack at a 60-minute window is $12.52 at a 33% cap and the 99.9th percentile take is zero. With one watcher the
  99.9th percentile take is the whole cap: $7.6M at 10%, $25.0M at 33%.
- **The cap holds honest withdrawals.** Past the cap, a payment waits until its checkpoint is a day old. On the
  reference venue's ten full days, withdrawals were 10% to 73% of the launch vault a day:

| Cap a day | Days it binds | Withdrawn dollars that wait a day |
|---|---|---|
| 10% | 9 of 10 | 64% |
| 20% | 8 of 10 | 32% |
| 33% | 2 of 10 | 15% |
| 50% | 1 of 10 | 9% |

The stated bound is that the attacker's 99.9th percentile take, an attack timed to the worst moment it can observe,
is zero. Two watchers on three providers each meet it at every window tried. The window stays at 60 minutes, since
it costs each withdrawal an hour and outlasts the shortest sequencer outage on record, and the cap rises to 33%,
which the reference venue's withdrawals reached on two days in ten.

No window covers two cases. An Arbitrum sequencer that censors watchers, whose forced inclusion through Ethereum
takes about a day, defeats any window shorter than that. A false checkpoint that survives its window and every
challenge can be paid in full once it is a day old.

### Price tolerances

These tables rest on the recording's first whole hour, 17:00 to 18:00 UTC on 2026-12-14, at both vantage points:
465,935 logged crypto quotes. The recording runs until 2026-12-21, and its week, a weekend and a US data release
included, replaces them; the per-quote values marked `RECORDING` in the proposal wait on it.

**An observer's view of a venue.** Both vantage points read the venues' books at the venues' own stamps, so they
agree closely with each other and with the node. Their distance from the node's logged quotes, in bps:

| Market | Source | Median | 99th | 99.99th | Largest, either vantage point |
|---|---|---|---|---|---|
| BTC-USD | Coinbase | 0.01 | 0.75 | 2.94 to 3.59 | 5.18 |
| BTC-USD | Kraken | 0.01 | 1.14 | 3.04 | 3.18 |
| ETH-USD | Coinbase | 0.01 | 0.80 | 3.67 to 6.35 | 9.79 |
| ETH-USD | Kraken | 0.01 | 0.59 | 4.11 to 4.70 | 5.50 |
| SOL-USD | Coinbase | 0.01 | 1.77 | 9.69 to 14.91 | 17.54 |
| SOL-USD | Kraken | 0.01 | 0.88 | 4.42 | 4.42 |

About half of the quotes match the observer's book exactly. The tails come from books the venue stamps in the same
millisecond, where an observer cannot tell which the node took, and from quiet books the node re-dated at a ping.
The index recomputed at each command's stamp sits up to 5.01 bps from the log's on BTC-USD, 6.91 on ETH-USD and 17.09
on SOL-USD, since it also carries the gap between the node's clock and the venues'. A watcher's recording is evidence
for a watcher, not for a vote: no voter can fetch it afterwards.

**What a voter can check: the venues' published trades.** Each logged quote's largest distance outside its source's
trade range within each window, in bps, and how often the window held no trade:

| Rule | Largest outside, BTC / ETH / SOL | Empty windows, worst market and source | Median room, worst |
|---|---|---|---|
| Trades within 1 s | 4.11 / 6.65 / 7.03 | 53.7% (SOL-USD, Kraken) | 1.76 |
| Trades within 2 s | 4.11 / 6.65 / 7.04 | 30.1% (SOL-USD, Kraken) | 2.64 |
| Trades within 5 s | 1.73 / 8.21 / 9.67 | 5.0% (SOL-USD, Kraken) | 3.52 |
| Trades within 10 s | 1.33 / 5.97 / 6.17 | 0.43% (ETH-USD, Kraken) | 5.28 |
| Trades within 30 s | 0.88 / 3.62 / 5.28 | 0 | 9.66 |
| The one-minute candle | 2.03 / 4.34 / 6.15 | 0 | 9.68 |

- **#1676's interim window is too short for Kraken.** Kraken trades a tenth as often as Coinbase, so within 2 seconds
  of a quote it printed no trade for 22% of ETH-USD quotes and 30% of SOL-USD's, and a vote on each would end
  inconclusive. Ten seconds leaves at most 0.43% of windows empty.
- **The rule with the least room is trades within 10 seconds,** at a tolerance of 7 bps, the largest honest distance
  outside its range rounded up. A skewed quote then passes anywhere up to 7 bps past the far edge of the window's
  trades, 12.3 bps from the venues' price at the median.
- **A quote's signed distance from the window's median trade** has a standard deviation of 0.89 bps on BTC-USD, 1.16
  on ETH-USD and 1.69 on SOL-USD, and its mean over the hour was 0.15, 0.09 and 0.61 bps. An hourly test of the index
  at clients' fills, over an hour of launch fills (5,541 on BTC-USD, 2,486 on ETH-USD, 627 on SOL-USD), catches any
  skew larger than the honest hour's mean or six standard errors of the fills' mean: 0.15, 0.14 and 0.61 bps.

### Bonds

Each kind's hold of an honest checkpoint (`model/holds.py`):

- **Availability:** 54 seconds. The node publishes a challenged 1 MB range, 1.1 MB of calldata, in 12 transactions
  at once.
- **Price:** 24 hours, the commit and reveal windows, whatever the outcome.
- **Replay:** 15.1 hours. A 104,400-command interval, 20 minutes at launch flow, takes 17 halvings. The griefer takes
  each of its own moves to the 30-minute deadline, the honest defender answers in 2 minutes, and the last step's
  proof takes 6 hours (#1678).

What one hold costs at launch flow: withdrawals during it wait half its length on average, $16.3M of them over a price
hold on the reference venue's median day, which at 10% a year is worth $2,000; and the house loses part of its
distributions while withdrawals are held. The launch-cap study's distributions run from $756k a day (tier 0, target
flow) to $6.09M (tier 3, current flow):

| Kind | Flow lost while held | House's loss over one hold | Interim bond | Proposed bond |
|---|---|---|---|---|
| Price | 10% | $76k to $609k | $25k | $100k |
| Price | 25% | $189k to $1.52M | $25k | $100k |
| Replay | 10% | $47k to $382k | $25k | $50k |
| Replay | 25% | $119k to $956k | $25k | $50k |
| Availability | 25% | $114 to $916 | $5k | $5k |

Each proposed bond covers the house's loss over one hold at the low distributions and a tenth of flow lost. Doubling
after each lost challenge then prices a sustained hold:

| Bonds | Largest multiple | Held with $1M | With $10M | With $100M |
|---|---|---|---|---|
| Interim | no limit | 156 h | 297 h | 415 h |
| Interim | 8 | 189 h | 1,269 h | 12,069 h |
| Proposed | no limit | 93 h | 234 h | 352 h |
| Proposed | 8 | 93 h | 449 h | 3,839 h |
| Proposed, every vote inconclusive | 8 | 117 h | 669 h | 6,069 h |

- **Unlimited doubling prices griefing out but lets an attacker price out honest challengers.** Raising the interim
  price bond 32 times costs $775k in lost challenges, after which an honest watcher challenging a false checkpoint must post
  $800k within the window. Capping the multiple at 8 keeps the most an honest challenger posts at $800k for price,
  $400k for replay and $40k for availability, which the operator's funded watcher holds; the cost is that griefing
  becomes linear past the cap, $800k a day-long hold.
- **An inconclusive challenge is the cheap hold.** A price challenge naming a quote whose reference window holds no
  trade ends inconclusive. At the interim 20% forfeit and a multiple of 8, $10M then holds withdrawals for 6,039 hours
  against 1,269 for lost challenges; the proposed 50% brings it to 669 hours at the proposed bonds.
- **A patient griefer** waiting out each 30-day halving holds withdrawals one day a month for $100k at the proposed
  price bond, 12 days a year for $1.2M.

### Watchers' rewards

Under #1674's decision, a watcher earns only from collateral slashed in the dispute it wins: the struck member's
self-bond, a losing defender's bond, and a price dispute's losing bonds and voters' slash. Its costs (`model/watchers.py`,
#1674's estimates): a server at $150 to $300 a month, chain providers at $50, Massive, TraderMade and Alpaca at $100
a month each for the non-crypto classes, and the interim bonds' $55,000 of capital at 5% a year. That is $5,150 a
year for a crypto-only watcher and $10,550 for one of every class.

| Watcher | Faults a year | Watchers racing | Break-even reward a fault | Self-bond at $0.01 a MONKEY |
|---|---|---|---|---|
| Every class | 0 | any | never | never |
| Every class | 0.1 | 3 | $317k | 31.7M MONKEY |
| Every class | 1 | 3 | $31.7k | 3.2M MONKEY |
| Every class | 1 | 10 | $106k | 10.6M MONKEY |
| Crypto only | 1 | 3 | $15.5k | 1.5M MONKEY |

- A rotation member's self-bond of 0.1% of MONKEY's supply, 5.26M MONKEY, pays a watcher racing two others at one
  fault a year once MONKEY is worth $0.006, and at a fault a decade once it is worth $0.06.
- The first operator has no self-bond, so a fault it signs pays its prover nothing, and with no faults no watcher
  earns. The operator therefore funds the launch's watchers. The window's bound needs two that it does not control,
  since its own watcher counts for nothing against an attack it makes: two independent watchers of every class beside
  its own, on different hosts and providers, cost about $32,000 a year.
- A manufactured fault takes only what its dispute slashes. A thief holding a member's key that proves the member's
  fault collects the member's self-bond; the operator proving its own fault collects nothing. No reserve pays
  rewards, so no reserve cap or per-close credit is needed.

### The vote

The vote resolves a price challenge with more than half of the revealed weight, provided it reaches 20% of all stake;
a vote without quorum ends the hold, which keeps the challenged checkpoint (`model/vote.py`). Weight is stake at the
block before the challenge, so an attacker buys or bribes it beforehand. Its take, keeping a false checkpoint past a
day, is the vault: $75.9M at launch, $484M at 10x. The staked value at which keeping one costs more than that, with
MONKEY's main pool a tenth of the staked value and MONKEY halving once the theft is public:

| Owner's share of stake | Others voting | Weight that blocks | Atomistic bribes | Bribes that count the fall | At 10x, counting the fall |
|---|---|---|---|---|---|
| 0 | 10% | none: quorum fails | never | never | never |
| 0 | 30% | 30% | $25.3B | $496M | $3.16B |
| 25% | 10% | 32.5% | $23.3B | $458M | $2.92B |
| 25% | 30% | 47.5% | $16.0B | $313M | $2.00B |
| 51% | 10% or more | 55.9% or more | any | any | any |

- **The owner's majority is the vote's security at launch.** Blocking needs more weight than the owner's honest vote
  and the others', more than all the stake outside it, so it is not for sale at any price. That holds only while the
  owner holds more than half the stake and votes every challenge, which its own watcher can do.
- **Quorum is a liability against a false checkpoint.** A vote that misses quorum keeps the checkpoint, so honest
  turnout below the quorum keeps a false checkpoint for nothing. A lower quorum protects against that; a higher one
  protects an honest checkpoint from a strike when turnout is low, which costs a pause, not the vault. The 20% quorum
  stands while the owner's share alone exceeds it.
- **A two-thirds majority helps the wrong side.** Keeping a false checkpoint needs more than a third of the revealed
  weight under it, half what a simple majority needs; striking an honest one needs twice the honest weight.
- **The slash deters only a losing side.** A winning attacker is never slashed. A 25% slash makes atomistic bribes
  2.5 times dearer, against bribes that count the fall it changes little.
- **Bribes are the cheap path.** A staker that does not count the fall in its own stake sells its vote for its slash
  risk, about 1% of its stake's value, and stake worth tens of billions would then be needed.

The windows stay at 12 hours each: each extra hour lengthens every griefing hold by an hour, and the owner's vote,
the one that decides at launch, needs no more.

### A skew inside the tolerance

A signer writing its own quotes moves every source of a market together, so the divergence check never fires, and
a single-source market has one quote to move. Leaving a source out of a two-source market leaves it without a price,
and a single-source market has none to leave out. What a skew just inside each rule takes a day (`model/skew.py`):

| Rule | Crypto skew | Skimming crypto fills, launch | At 10x | Own round trips, best class |
|---|---|---|---|---|
| Interim, per quote | 25 bps | $43.9M | $439M | $21.6M (crypto) |
| Proposed, per quote, trades within 10 s | 12.3 bps | $21.6M | $216M | $9.5M (crypto) and $658k (index) |
| Hourly fill test | 0.15 to 0.61 bps | $262k | $2.62M | none |

At the interim index, commodity and equity tolerances of 10 bps, skimming those classes takes $5.3M a day at launch
flow and $53M at 10x, and the signer's own round trips go wherever the total cap's $61M earns the most. Neither a
skim nor a round trip is struck, since the checkpoints are honest about the quotes they log, so neither is bounded by
the window or the cap: only by the exposure caps, the spreads and a test like the hourly one. Once the house is
behind on the day, stress level 2's 10 bps on every fill leaves the proposed per-quote rule's round trips $180k a day.

## Method

### The attacker and what it controls

The attacker holds the signer's key, from the enclave or an enclave whose memory a host corrupts (#1664's threat). It
can sign checkpoints over any history, log quotes of its own choosing, and withdraw against its checkpoints once the
vault allows. It cannot forge client signatures, change the contracts or stop watchers reading the chain beyond the
outages modelled.

### The window and the cap

`model/window.py` draws, over a 5,000-year horizon, the outages of Arbitrum's sequencer, of each chain provider and of
each watcher's host, each an alternating renewal process:

- **The sequencer:** Arbitrum One's four recorded outages (2021-09-14, about 45 minutes; January 2022, about 7 hours;
  June 2023, about 2 hours; 2023-12-15, 2 to 3 hours), four in 4.3 years, durations drawn from them.
- **A chain provider,** *estimate*: four outages a year of a median 30 minutes, log-normal with a long tail.
- **A watcher's host,** *estimate*: a fault a month, four in five back within a median 5 minutes and one in five
  needing a person, a median 4 hours.

A watcher is blind while its host is down or every provider it uses is. Each attack posts at a time the sequencer is
up, at random or as a provider's outage starts. Each watcher lands its challenge at its first unblinded moment, after
replaying what it missed at its rate less the log's, after 15 seconds of detection and 5 of posting, and after 5
minutes' grace for an availability fault; a watcher blinded again before it is ready waits again. A challenge whose
moment falls in a sequencer outage lands when the sequencer resumes, with the attacker's withdrawal taken to win
that first block. The attacker takes nothing if the first challenge lands before the window ends, the cap if it
lands before the checkpoint is a day old, and the vault after. 2,000,000 attacks at random times and every provider
outage's start, about 40,000, per setting.

### Bonds

`model/holds.py` takes each kind's hold for an honest checkpoint (above), the withdrawals held during it at the
reference venue's median day and the house's lost distributions at a share of its flow, and buys holds cheapest hour
first across kinds, each kind's bond doubling after every loss up to a largest multiple, a price challenge ending
inconclusive forfeiting only its share. The bond inflation attack raises a kind's bond by losing challenges, then
attacks.

### Rewards and the vote

`model/watchers.py` sets a watcher's yearly costs against the fault rate times its chance of winning the race
(one in the number racing) times the reward. `model/vote.py` computes the weight an attacker needs to block or to
strike from the honest turnout, the owner's share counted as always voting, and its cost the cheaper of buying it
through a constant-product pool and holding it through the 28-day cooldown while MONKEY falls, or bribing stake
that does not vote honestly at its expected slash, and, if it counts it, its fall. Bisection finds the staked value
at which that cost exceeds the vault.

### Price tolerances and the skew

Two measures, both of honest quotes, since the node logged what the venues sent:

- **Observers.** `derive/quotes.py` reads, for every quote the node logged, each vantage point's newest book of the
  quote's source stamped at or before the quote's effective time, on either of Coinbase's hosts for `coinbase` since
  the node keeps the later-stamped of a source's quotes, and records the distance between the logged mid and that
  book's mid. An observer whose newest book is more than 5 seconds older than the quote had no view of it and is
  counted apart. It also recomputes the engine's index (`crates/core/src/price.rs`: the median of the quotes stamped
  within `max_age_ms`, two averaged) at each command's stamp, from the log's quotes and from the observer's books.
- **References.** `derive/references.py` reads, for every logged quote, its source's published trades within 1, 2, 5,
  10 and 30 seconds of its effective time and in its one-minute candle, and records how far the quote sits outside
  their range (zero inside it), whether the window held no trade, the room the range leaves a skewed quote, and the
  quote's signed distance from the window's median trade.

Hours are split by their Parkinson volatility against the rogue-operator study's year of hourly candles: the calm
half and the top 1%. A rule's tolerance must exceed the largest honest distance it sees, or an honest quote fails a
vote; the room a skew gets is that tolerance plus the range's far edge. The hourly fill test's bound is the larger of
the largest honest hourly mean signed distance and six standard errors of a mean over an hour of the market's launch
fills: 5,541 an hour on BTC-USD, 2,486 on ETH-USD and 627 on SOL-USD, from the rogue-operator study's fill sizes.

`model/skew.py` prices a skew of `s` bps two ways: skimming every client fill of the class by `s` (an upper bound,
since it needs each order's direction, which a signer writing its own log has), and the signer's own round trips,
`2s` each less the first spread band on both fills and the 10% profit fee, each held 15 minutes, the launch fee
curve's base, on positions at each market's exposure cap and together at most the $61M total cap, 96 cycles a day
for a market open around the clock. At stress level 2, which the house's loss over a day triggers, each fill also
pays 10 bps.

## Data and sources

- **The venues, from two vantage points.** `fetch/record_venues.py` records Coinbase's and Kraken's books, trades and
  clocks for BTC-USD, ETH-USD and SOL-USD on the channels the trading server reads: Coinbase Advanced Trade's
  `level2`, Coinbase Exchange's `level2_batch` and Kraken's v2 `book` at depth 10. It writes the top of book each time
  it changes, stamped with the venue's time and the recording machine's clock, every trade, and the venue's clock
  from heartbeats and pings. It checks Kraken's checksum and Coinbase's sequence numbers as the trading server's
  adapters do, and reconnects when either fails. It runs from 2026-12-14 at two vantage points, in the United
  Kingdom and in Poland (an OVH server whose clock NTP holds within a millisecond); a third, in another region, waits
  on a cloud account.
- **A node's log.** A dev node built from `main` at `e76e932c7` prices the same markets from the live venues,
  connected as production connects (`fetch/node_config.py`), and logs each quote it takes as a `Prices` command. It
  runs beside the recording.
- **The venues' published trades.** `fetch/history.py` pulls every Coinbase Exchange and Kraken trade of each recorded
  hour through the rogue-operator study's checked pulls. Coinbase Advanced Trade and Exchange report the same trades.
  `fetch/kraken_ohlc.py` saves Kraken's one-minute candles, which its endpoint serves for only the newest twelve
  hours, every six hours.
- **The chain.** `chain/measure.py` and `chain/src/RangeProbe.sol`, from staging key 27, on Arbitrum Sepolia
  (`data/derived/chain_measure.json` holds every transaction); Arbitrum One read through ArbGasInfo and NodeInterface,
  read-only. `postCheckpoint`'s gas is the repository's own: 137,726 gas in the call for an accepted ECDSA post with a
  parent (`contracts/test/Checkpoints.t.sol`) and 1,811,340 for the hybrid post (#1634's recorded snapshot).
- **The replay at launch scale.** `sequencer::recovery_scale::bench::replay_bench` on this release, 100,000 accounts,
  an hour of launch flow (623,978 commands) and an hour of ten times it (923,569), each replayed twice
  (`data/derived/replay_bench.json`).
- **Flow, house and vault.** The cap calibration's flow (`research/cap-calibration/data/derived/`), its reference
  venue's daily withdrawals and USDC, the launch-cap study's distributions, and the production genesis's caps,
  spreads and price rules (`config/production-genesis.toml`).

## Limits

- **The recording is a week and two vantage points.** The issue asks for three regions. Both vantage points see the
  venues' books at the venues' own stamps, so the distances they measure are near identical; a third region would
  test the same.
- **No non-crypto class is measured yet.** FX, index, commodity and equity tolerances need the vendors' quote history
  (Massive, TraderMade, Alpaca), one key each, which this machine does not hold; the interim tolerances stand for
  them.
- **Outage rates are estimates** but for the sequencer's. Real watchers may share hosting, software and providers in
  ways the model does not see; the shared-provider rows show what that costs.
- **The window model leaves out** a sequencer that censors watchers, an attacker that can cause a sequencer outage,
  and watchers' software faults.
- **The hold costs rest on a guessed flow loss.** Nothing measures how much of its flow the house loses while
  withdrawals are held; the tables span a tenth to half.
- **The vote model is static.** Turnout, the owner's share, the pool's depth and MONKEY's fall after a theft are
  inputs, not data, and an attacker that accumulates stake slowly pays less impact than the pool model charges.
- **The skew's skimming figure is a bound,** and its round trips leave out the toxicity score's add-on and the
  exposure clients' own positions take of the caps.
- **The reference venue's withdrawals** come from ten days after its launch, at higher churn than a mature book.

## Re-running

From a virtualenv outside the repository (Python 3.12 or newer), in this directory:

```sh
python3 -m venv /tmp/watcher-venv && /tmp/watcher-venv/bin/pip install -r requirements.txt
/tmp/watcher-venv/bin/python -I -m pytest tests          # the models on hand-worked cases
/tmp/watcher-venv/bin/python -I run.py all               # every stage, then results/
```

`run.py all` reads only the committed `data/derived/` and the other studies' committed data, needs no network, and
takes about four minutes; a second run writes the same files.

To rebuild the data:

```sh
# At each vantage point, for a week or more, and the node beside one of them:
python -I fetch/record_venues.py data/raw/<vantage point> 777600
while :; do python -I fetch/kraken_ohlc.py data/raw/<vantage point>/ohlc; sleep 21600; done
python -I fetch/node_config.py ../../config/dev.toml data/raw/node/config.toml data/raw/node/data
engine run --config data/raw/node/config.toml
# Once the recording ends:
python -I fetch/history.py data/raw <first hour YYYYmmddHH> <last hour YYYYmmddHH>
python -I derive/quotes.py data/raw/node/data/log data/derived local=data/raw/local ovh=data/raw/ovh
python -I derive/references.py data/raw/node/data/log data/raw data/derived
# The chain, from a funded Arbitrum Sepolia key, and the replay at launch scale:
python -I chain/measure.py data/raw/chain/measure.json <mnemonic file> <index>
python -I derive/chain.py data/raw/chain/measure.json data/raw/node/data/log data/derived/chain_measure.json
REPLAY_BENCH_DIR=<dir> cargo test -p engine-node --lib sequencer::recovery_scale::bench::replay_bench -- --ignored --nocapture
python -I derive/replay.py data/derived/replay_bench.json launch=<launch output> 10x=<ten times output>
```

Raw data goes to `data/raw/`, which is gitignored. The models are in [`model/`](model), their tests in
[`tests/`](tests), and every result in [`results/`](results).

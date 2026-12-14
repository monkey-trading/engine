# Watcher calibration

This study sets the values the paid watchers leave to evidence: the challenge window and the cap on what is paid
against young checkpoints, each asset class's price tolerance, the challenge bonds, the self-bond that rewards paid
only from slashed collateral need, and the staker vote's rules. Its proposal is in
[`results/proposal.toml`](results/proposal.toml).

- **The window and the cap.** With two independent watchers, each reading and posting through three chain providers,
  a false checkpoint went unchallenged for its window in one of 2,000,000 simulated attacks, when Arbitrum's sequencer
  stopped in the seconds after the post. That holds from a 30-minute window up, so the 60-minute window stands. A
  price fault, which every watcher checks against the same market data, goes unchallenged in 1.6 in 10,000 at 60
  minutes, while that data is down. One watcher misses 0.12% of attacks, and two watchers on one shared provider miss
  24% of attacks timed to its outage: the watchers' independence matters far more than the window's length. The
  interim cap of 10% of the vault's USDC a day would hold 64% of honest withdrawal dollars for a day on the reference
  venue's days; 33% holds 15%. The study proposes 33%.
- **Price tolerances.** A per-quote tolerance cannot bound what a signer writing its own quotes takes. At the interim
  25 bps on crypto it skims $43.9M a day from client fills at launch flow, and at the per-quote rule the recording
  supports, trades within 10 seconds and 7 bps, still $20.0M. An hourly test of the index at clients' fills catches
  far smaller skews; on the hours recorded so far it leaves $1.5M a day. The recording runs until 2026-12-21, and the
  crypto values wait on it; the other classes wait on the vendors' quote histories.
- **Bonds.** A price challenge of an honest checkpoint holds withdrawals for its 24-hour vote and costs the house
  $76k to $609k of distributions at a tenth of its flow lost, against an interim bond of $25k. The study proposes
  $100k for price, $50k for replay and $5,000 for availability, each doubling after a loss to at most 8 times, half of
  an inconclusive challenge's bond forfeited. Then $1M of lost bonds holds withdrawals for 102 hours and $10M for 449.
- **Rewards.** Paid only from collateral slashed in the dispute, a watcher of every class, at $15,550 a year with
  the proposed bonds' capital, breaks even at a reward of $46,650 a fault if one provable fault a year is raced by
  three watchers, and never if faults never happen. The first operator has no self-bond, so the operator funds the
  launch's watchers: its own, holding the capital to challenge after a bond-inflation attack, and two independent of
  it, about $101,000 a year.
- **The vote.** At launch the owner's stake decides it. With the owner holding 51% of the stake, a tenth of the rest
  voting, keeping a false checkpoint means staking new MONKEY past their 55.9%, which costs more than the launch vault
  once $174M is staked, and more than the vault at ten times launch flow once $1.11B is. Without the owner's share,
  bribing stakers that count MONKEY's fall needs $595M to $992M staked, and bribing ones that do not, tens of billions.
  A vote whose honest turnout misses the 20% quorum keeps a false checkpoint for nothing, and a two-thirds majority
  halves the weight that keeps one: the simple majority stands.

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

Measured on Arbitrum Sepolia on 2026-12-14, by publishing real log entries through a probe contract that extends the
command prefix as the trading server does (`chain/measure.py`), each publication's prefix checked against the one
computed off chain, and by posting signed checkpoints to the repository's `Vault` deployed there (`chain/checkpoint.py`);
priced at Arbitrum One's prices read the same hour:

- **Transaction size.** The sequencer included a transaction carrying 94,884 bytes of calldata and silently dropped
  ones of 95,972, 99,780 and 109,572 bytes: the RPC endpoint accepted each and none was ever included. A publication
  transaction carries at most about 94 KB.
- **Gas.** A transaction's gas limit is 32 million and the chain sustains 7 million gas a second. Publishing costs
  17.8 gas a byte of calldata to execute, with 20,877 gas a transaction, and Arbitrum One charges a further 0.86 gas
  a byte, and 2,515 a transaction, for posting the data to Ethereum at the day's Ethereum base fee estimate of 0.006
  gwei. A fresh storage slot costs 22,450 gas. An ECDSA checkpoint post with a parent used 141,294 gas, the first
  174,907.

| What | Transactions | Gas | At today's prices | At 100 times them |
|---|---|---|---|---|
| A range of 1,000 commands of 800 bytes | 10 | 16.6M | $0.48 | $48 |
| A range of 1 MB | 12 | 20.8M | $0.60 | $60 |
| A 20-minute checkpoint interval at launch flow | 969 | 1.74B | $50 | $5,002 |
| A 20-minute interval at 10x flow | 2,928 | 5.24B | $151 | $15,120 |
| Checkpoint v2, ECDSA, measured | 1 | 144k | $0.004 | $0.42 |
| Checkpoint v3, hybrid (ECDSA and ML-DSA-65) | 1 | 1.97M | $0.06 | $5.67 |

Prices are at Arbitrum One's base fee of 0.02 gwei and ETH at $1,441. A whole interval takes 248 seconds of the
whole chain's sustained capacity at launch flow and 749 seconds at 10x, so publishing whole intervals is not
practical; points through the interval that bound a challenged range to 1,000 commands or 1 MB are. The publication's
gas, under a dollar a range at today's prices, is no floor that matters for the bonds. A v3 hybrid checkpoint is the
measured ECDSA post, the ML-DSA-65 check (1,673,614 gas more in the call, as the hybrid vault's tests record it), its
signature's calldata and four fresh storage slots; the ML-DSA check is 85% of its gas. Posted every 20 minutes, it
costs about $4 a day at today's prices.

### The window and the cap

The Monte Carlo (`model/window.py`) races each attack against every watcher's first moment of seeing the chain and
posting to it. Its chance that no challenge lands within the window, at launch flow, for a proof or replay fault, and
for a price fault, whose market data every watcher shares:

| Watchers | Fault | Timing | 10 min | 30 min | 60 min | 120 min | 240 min |
|---|---|---|---|---|---|---|---|
| 2, three providers each | proof or replay | random | 1.0e-06 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 |
| 2, three providers each | proof or replay | at a provider's outage | 0 | 0 | 0 | 0 | 0 |
| 2, three providers each | price | random | 5.6e-04 | 3.1e-04 | 1.6e-04 | 5.9e-05 | 1.5e-05 |
| 3, three providers each | proof or replay | either | 0 | 0 | 0 | 0 | 0 |
| 1, three providers | proof or replay | random | 0.15% | 0.14% | 0.12% | 0.10% | 0.06% |
| 2, a provider each | proof or replay | at a provider's outage | 0.19% | 0.08% | 0.03% | 0.01% | 0 |
| 2, one shared provider | proof or replay | at its outage | 86.7% | 50.1% | 24.1% | 8.2% | 1.8% |

- **Two independent watchers make the window's length nearly irrelevant for proofs and replays.** Their misses come
  only from a sequencer outage that starts in the seconds after the false checkpoint posts and outlasts the window;
  60 minutes outlasts Arbitrum's shortest recorded outage. An availability fault, which waits 5 minutes for the range
  to be served, misses 6.5e-06 at 60 minutes.
- **A price fault waits on the market data.** While the venue or vendor every watcher checks against is down, no
  watcher can judge a quote, and more watchers do not help: three miss as often as two. Each hour of window cuts the
  misses by about two thirds.
- **A watcher's independence is what counts.** Watchers that share one chain provider are blind together while it
  is down, and an attacker that reads the provider's status page posts as its outage starts. Each watcher failing
  over across three providers removes that. The same holds for hosting.
- **The replay never limits detection.** At launch scale the replay ran at 25,091 commands a second on launch flow's
  log and 14,577 on ten times it, against the log's 87 and 263: a watcher back from an hour's outage replays it in 13
  seconds at launch flow and 65 at 10x. At a fifth of those rates the results do not change. Neither do the latency
  tails: a poll of up to 15 seconds, the stream's or the archive tail's lag of a median second, and an inclusion
  delay of a median 2 seconds, 60 in congestion.
- **The cap bounds the take only if every watcher misses.** With two watchers on three providers each, the mean take
  per attack at a 60-minute window and a 33% cap is $12.52 for a proof or replay fault and $3,955 for a price fault,
  and the 99.9th percentile take is zero for both. With one watcher the 99.9th percentile take is the whole cap: $7.6M
  at 10%, $25.0M at 33%.
- **The cap holds honest withdrawals.** Past the cap, a payment waits until its checkpoint is a day old. On the
  reference venue's ten full days, withdrawals were 10% to 73% of the launch vault a day:

| Cap a day | Days it binds | Withdrawn dollars that wait a day |
|---|---|---|
| 10% | 9 of 10 | 64% |
| 20% | 8 of 10 | 32% |
| 33% | 2 of 10 | 15% |
| 50% | 1 of 10 | 9% |

The stated bound is that the attacker's 99.9th percentile take, an attack timed to the worst moment it can observe,
is zero. Two watchers on three providers each meet it at every window tried, for proofs, replays, availability and
prices. The window stays at 60 minutes, since it costs each withdrawal an hour, outlasts the shortest sequencer outage
on record and cuts a price fault's misses to 1.6 in 10,000; the cap rises to 33%, which the reference venue's
withdrawals reached on two days in ten.

No window covers two cases. An Arbitrum sequencer that censors watchers, whose forced inclusion through Ethereum
takes about a day, defeats any window shorter than that. A false checkpoint that survives its window and every
challenge can be paid in full once it is a day old.

### Price tolerances

These tables rest on the recording's first hours at both vantage points, from 17:09 to 19:20 UTC on 2026-12-14:
825,261 logged crypto quotes for the observers, and the first two whole hours for the published-trade rules, whose
trades are fetched an hour after each closes. The recording runs until 2026-12-21, and its week, a weekend and a US
data release included, replaces them; the values marked `RECORDING` in the proposal wait on it.

**An observer's view of a venue.** Both vantage points read the venues' books at the venues' own stamps, so they
agree closely with each other and with the development trading server. Their distance from its logged quotes, in
bps:

| Market | Source | Median | 99th | 99.99th | Largest, either vantage point |
|---|---|---|---|---|---|
| BTC-USD | Coinbase | 0.01 | 0.74 to 0.78 | 3.57 to 4.74 | 8.40 |
| BTC-USD | Kraken | 0.01 | 1.16 to 1.19 | 2.94 | 3.18 |
| ETH-USD | Coinbase | 0.01 | 0.70 to 0.77 | 3.67 to 3.77 | 9.79 |
| ETH-USD | Kraken | 0.01 | 0.56 | 2.05 to 4.39 | 4.98 |
| SOL-USD | Coinbase | 0.01 | 1.76 to 1.77 | 13.24 to 15.00 | 17.54 |
| SOL-USD | Kraken | 0.01 | 0.88 to 0.89 | 2.65 to 5.31 | 5.31 |

About half of the quotes match the observer's book exactly. The tails come from books the venue stamps in the same
millisecond, where an observer cannot tell which the trading server took, and from quiet books it re-dated at a ping.
The index recomputed at each command's stamp, by the engine's rule, sits up to 5.63 bps from the log's on BTC-USD,
8.09 on ETH-USD and 17.09 on SOL-USD, since it also carries the gap between the trading server's clock and the
venues'. A watcher's recording is evidence for a watcher, not for a vote: no voter can fetch it afterwards.

**What a voter can check: the venues' published trades.** Each logged quote's largest distance outside its source's
trade range within each window, in bps, and how often the window held no trade:

| Rule | Largest outside, BTC / ETH / SOL | Empty windows, worst market and source | Median room, worst |
|---|---|---|---|
| Trades within 2 s | 4.11 / 6.65 / 7.95 | 28.2% (SOL-USD, Kraken) | 2.63 |
| Trades within 10 s | 1.33 / 5.97 / 6.17 | 0.33% (ETH-USD, Kraken) | 4.41 |
| The one-minute candle from trades | 2.03 / 4.34 / 6.15 | 0 | 8.83 |

- **A window of 2 seconds is too short for Kraken.** Kraken trades a tenth as often as Coinbase, so within 2 seconds
  of a quote it printed no trade for 23% of ETH-USD quotes and 28% of SOL-USD's, and a vote on each would end
  inconclusive. Ten seconds leaves at most 0.33% of windows empty.
- **The rule with the least room is trades within 10 seconds,** at a tolerance of 7 bps, the largest honest distance
  outside its range rounded up. A skewed quote then passes anywhere up to 7 bps past the far edge of the window's
  trades, 11.4 bps from the venues' price at the median.
- **Kraken's own published candles** are saved every six hours, since its endpoint serves only the newest twelve
  hours; the hours since the last save have none yet, so the rule's empty windows, 43% to 49% so far, measure the
  schedule, not the venue.
- **The hourly fill test.** At each logged command's stamp, the index's distance from the mean of both venues' trades
  within 10 seconds has a standard deviation of 1.21 bps on BTC-USD, 1.57 on ETH-USD and 1.77 on SOL-USD. Signed by
  the direction a client chasing the price fills in, the index's move over the 5 seconds before, its honest hourly
  mean is 0.44, 0.61 and 0.59 bps: momentum flow biases the test, so its bound starts there. Set at one honest failure
  a year across the three markets' hours, from the spread of the honest hourly means and the sampling noise of an
  hour's fills counted 10 seconds apart, the bound is 0.83, 0.96 and 1.25 bps. Two hours give a rough spread; the
  week sets it.

### Bonds

Each kind's hold of an honest checkpoint (`model/holds.py`):

- **Availability:** 54 seconds. The trading server answers a challenge by publishing the range, 1.1 MB of calldata,
  in 12 transactions one after another.
- **Price:** 24 hours, the commit and reveal windows, whatever the outcome.
- **Replay:** 15.1 hours. A 104,400-command interval, 20 minutes at launch flow, takes 17 halvings. The griefer takes
  each of its own moves to the 30-minute deadline, the honest defender answers in 2 minutes, and the last step's proof
  takes 6 hours.

What one hold costs at launch flow: withdrawals during it wait half its length on average, $16.3M of them over a price
hold on the reference venue's median day, which at 10% a year is worth $2,233; and the house loses part of its
distributions while withdrawals are held. The launch-cap study's distributions run from $756k a day (tier 0, target
flow) to $6.09M (tier 3, current flow):

| Kind | Flow lost while held | House's loss over one hold | Interim bond | Proposed bond |
|---|---|---|---|---|
| Price | 10% | $76k to $609k | $25k | $100k |
| Price | 25% | $189k to $1.52M | $25k | $100k |
| Replay | 10% | $47k to $382k | $25k | $50k |
| Replay | 25% | $119k to $956k | $25k | $50k |
| Availability | 25% | $118 to $951 | $5k | $5k |

Each proposed bond covers the house's loss over one hold at the low distributions and a tenth of flow lost. Doubling
after each lost challenge then prices a sustained hold. The longest hold each budget buys, searched over every count
of each kind:

| Bonds | Largest multiple | Held with $1M | With $10M | With $100M |
|---|---|---|---|---|
| Interim | no limit | 165 h | 298 h | 415 h |
| Interim | 8 | 189 h | 1,269 h | 12,069 h |
| Proposed | no limit | 102 h | 234 h | 352 h |
| Proposed | 8 | 102 h | 449 h | 3,839 h |
| Proposed, every vote inconclusive | 8 | 126 h | 669 h | 6,069 h |

- **Unlimited doubling prices griefing out but lets an attacker price out honest challengers.** Raising the proposed
  price bond 32 times costs $3.1M in lost challenges, after which an honest watcher challenging a false checkpoint must
  post $3.2M within the window. Capping the multiple at 8 keeps the most an honest challenger posts at $800k for price,
  $400k for replay and $40k for availability, which the operator's own watcher holds; past the cap griefing becomes
  linear, $800k a day-long hold.
- **An inconclusive challenge is the cheap hold.** A price challenge naming a quote whose reference window holds no
  trade ends inconclusive. At the interim 20% forfeit and a multiple of 8, $10M holds withdrawals for 6,048 hours
  against 1,269 for lost challenges; the proposed 50% brings it to 669 hours at the proposed bonds.
- **A patient griefer** waiting out each 30-day halving holds withdrawals one day a month for $100k at the proposed
  price bond, 292 hours a year for $1.2M.
- **The interval's length moves the replay hold.** The replay bench's hour of launch flow held 173 commands a second
  against the runbook's 87; at that rate a 20-minute interval takes 18 halvings and holds 15.6 hours, which costs the
  house $49k at the low distributions and a tenth of flow lost, still under the proposed replay bond.

### Watchers' rewards

A watcher earns only from collateral slashed in the dispute it wins: the struck member's self-bond, a losing
defender's bond, and a price dispute's losing bonds and voters' slash (`model/watchers.py`). Its costs, from the
rewards decision's estimates: a server at $150 to $300 a month, chain providers at $50, Massive, TraderMade and Alpaca
at $100 a month each for the non-crypto classes, and its bonds' capital at 5% a year, one challenge of each kind at the
proposed bonds, $155,000. That is $10,150 a year for a crypto-only watcher and $15,550 for one of every class.

| Watcher | Faults a year | Watchers racing | Break-even reward a fault | Self-bond at $0.01 a MONKEY |
|---|---|---|---|---|
| Every class | 0 | any | never | never |
| Every class | 0.1 | 3 | $466k | 46.7M MONKEY |
| Every class | 1 | 3 | $46.7k | 4.7M MONKEY |
| Every class | 1 | 10 | $156k | 15.6M MONKEY |
| Crypto only | 1 | 3 | $30.5k | 3.0M MONKEY |

- A rotation member's self-bond of 0.1% of MONKEY's supply, 5.26M MONKEY, pays a watcher of every class racing two
  others at one fault a year once MONKEY is worth $0.009, and at a fault a decade once it is worth $0.09.
- The first operator has no self-bond, so a fault it signs pays its prover nothing, and with no faults no watcher
  earns. The operator therefore funds the launch's watchers. The window's bound needs two that it does not control,
  since its own watcher counts for nothing against an attack it makes, and the bond cap needs one watcher holding the
  capital to challenge at 8 times every bond, $1.24M, which is the operator's own: $69,800 a year for it, and $15,550
  for each independent one, about $101,000 a year in all.
- A manufactured fault takes only what its dispute slashes. A thief holding a member's key that proves the member's
  fault collects the member's self-bond; the operator proving its own fault collects nothing. No reserve pays
  rewards, so no reserve cap or per-close credit is needed.

### The vote

The vote resolves a price challenge with more than half of the revealed weight, provided it reaches 20% of all stake;
a vote without quorum ends the hold, which keeps the challenged checkpoint (`model/vote.py`). Weight is stake at the
block before the challenge, so an attacker buys or bribes it beforehand. Bought stake is new stake bought over the
weeks before, priced by its impact, linear against a depth (the dollars of buying that would double MONKEY's price),
and by its fall once the theft is public, while the 28-day cooldown locks it. A bribed voter who would have voted
honestly counts twice, its vote leaving the honest side. The take, keeping a false checkpoint past a day, is the
vault: $75.9M at launch, $484M at 10x. The staked value at which keeping one costs more than that, the depth equal to
the staked value and MONKEY halving once the theft is public:

| Owner's share of stake | Others voting | Weight that blocks | Atomistic bribes | Bribes that count the fall | At 10x, counting the fall |
|---|---|---|---|---|---|
| 0 | 10% | none: quorum fails | never | never | never |
| 0 | 30% | 30% | $50.6B | $992M | $6.33B |
| 25% | 10% or 30% | 32.5% or 47.5% | $30.3B | $595M | $3.80B |
| 51% | 10% | 55.9% | $174M | $174M | $1.11B |
| 51% | 30% | 65.7% | $139M | $139M | $889M |

- **The owner's majority sets the stake to buy.** Bribery cannot win against the owner's honest vote and the others',
  more than all the stake outside them, so the attacker must stake new MONKEY past their weight. That costs more than
  the launch vault once the stake is worth $139M to $174M, and more than the vault at 10x once it is worth $0.9B to
  $1.1B. It holds only while the owner holds more than half the stake and votes every challenge, which its own watcher
  can do.
- **Without the owner's majority, the stake to bribe is the trusted stake.** Switching an honest voter counts twice,
  so under a simple majority the attacker bribes exactly as much stake as the owner holds; with no trusted stake it
  bribes half the honest turnout. A staker that does not count the fall sells its vote for its slash risk, about 1%
  of its stake's value, and stake worth tens of billions would then be needed.
- **Quorum is a liability against a false checkpoint.** A vote that misses quorum keeps the checkpoint, so honest
  turnout below the quorum keeps a false checkpoint for nothing. A lower quorum protects against that; a higher one
  protects an honest checkpoint from a strike when turnout is low, which costs a pause, not the vault. The 20% quorum
  stands while the owner's share alone exceeds it.
- **A two-thirds majority helps the wrong side.** Keeping a false checkpoint needs more than a third of the revealed
  weight under it, half what a simple majority needs: with the owner at 51%, bribes then win, and corruption costs
  more than the launch vault only once $583M is staked, against $174M under a simple majority.
- **The slash deters only a losing side.** A winning attacker is never slashed. A 25% slash makes atomistic bribes
  2.5 times dearer; against bribes that count the fall it changes little.

The windows stay at 12 hours each: each extra hour lengthens every griefing hold by an hour, and the owner's vote,
the one that decides at launch, needs no more.

### A skew inside the tolerance

A signer writing its own quotes moves every source of a market together, so the divergence check never fires, and
a single-source market has one quote to move. Leaving a source out of a two-source market leaves it without a price,
and a single-source market has none to leave out. What a skew just inside each rule takes a day (`model/skew.py`):

| Rule | Crypto skew | Skimming crypto fills, launch | At 10x | The signer's own round trips |
|---|---|---|---|---|
| Interim, per quote | 25 bps | $43.9M | $439M | $21.6M (crypto) and $658k (index) |
| Proposed, per quote, trades within 10 s | 11.4 bps | $20.0M | $200M | $8.6M (crypto) and $658k (index) |
| Hourly fill test | 0.83 to 1.25 bps | $1.53M | $15.3M | $6.6M (index) |

At the interim index, commodity and equity tolerances of 10 bps, skimming those classes takes $5.3M a day at launch
flow and $53M at 10x, and the signer's own round trips go wherever the $61M total cap earns the most: with crypto's
edge gone under the hourly test, to the index markets. The hourly test covers crypto only until the other classes'
histories are measured. Neither a skim nor a round trip is struck, since the checkpoints are honest about the quotes
they log, so neither is bounded by the window or the cap: only by the exposure caps, the spreads and a test like the
hourly one. Once the house is behind on the day, stress level 2 charges each fill 10 bps and four times its size
spread, which leaves the interim rule's crypto round trips $5.4M a day and the proposed rule's none.

## Method

### The attacker and what it controls

The attacker holds the signer's key, from the enclave or an enclave whose memory a host corrupts. It can sign
checkpoints over any history, log quotes of its own choosing, and withdraw against its checkpoints once the vault
allows. It cannot forge client signatures, change the contracts or stop watchers reading the chain beyond the outages
modelled.

### The window and the cap

`model/window.py` draws, over a 5,000-year horizon, the outages of Arbitrum's sequencer, of each chain provider, of
each watcher's host and of the market data a price fault is checked against, and Arbitrum's congestion, each an
alternating renewal process:

- **The sequencer:** Arbitrum One's four recorded outages (2021-09-14, about 45 minutes; January 2022, about 7 hours;
  June 2023, about 2 hours; 2023-12-15, 2 to 3 hours), four in 4.3 years, durations drawn from them.
- **A chain provider,** *estimate*: four outages a year of a median 30 minutes, log-normal with a long tail.
- **A watcher's host,** *estimate*: a fault a month, four in five back within a median 5 minutes and one in five
  needing a person, a median 4 hours.
- **Congestion,** *estimate*: a dozen episodes a year of a median hour, in which inclusion takes a median 60 seconds,
  log-normal, against 2 seconds otherwise.
- **The market data,** *estimate*, for a price fault only: an outage a month of a median 20 minutes, which blinds
  every watcher at once, since each checks a quote against the same venue or vendor.

A watcher is blind while its host is down, every provider it uses is down or, for a price fault, the market data is.
Each attack posts at a time the sequencer is up, at random or as a provider's outage starts. Each watcher sees the
checkpoint after a poll of up to 15 seconds and the signed stream's or the archive tail's lag, a median second,
log-normal. A watcher that was blind first replays the log from when it went blind to the checkpoint's seq at its
replay rate; an availability fault waits 5 minutes more for the range to be served; and the challenge lands after the
inclusion delay. A watcher blinded again before it lands starts over. A challenge whose moment falls in a sequencer
outage lands when the sequencer resumes, with the attacker's withdrawal taken to win that first block. The attacker
takes nothing if the first challenge lands before the window ends, the cap if it lands before the checkpoint is a day
old, and the vault after. Each setting runs 2,000,000 attacks at random times, and an attack at every provider
outage's start: 19,952 to 99,657, by how many providers the setting holds.

### Bonds

`model/holds.py` takes each kind's hold for an honest checkpoint (above), the withdrawals held during it at the
reference venue's median day and the house's lost distributions at a share of its flow. It finds the longest hold a
budget buys by trying every count of availability and price challenges, each kind's bond doubling after every loss up
to a largest multiple, with replay challenges taking what is left; a price challenge ending inconclusive forfeits only
its share. The bond inflation attack raises a kind's bond by losing challenges, then attacks.

### Rewards and the vote

`model/watchers.py` sets a watcher's yearly costs against the fault rate times its chance of winning the race (one in
the number racing) times the reward. `model/vote.py` computes the weight an attacker needs to block or to strike from
the honest turnout, the owner's share counted as always voting, and its cost the cheaper of buying new stake and
bribing: switching participating voters, other than the owner, before recruiting stake that would not vote, each
bribed dollar paid its expected slash and, if it counts it, its fall. Bisection finds the staked value at which that
cost exceeds the vault.

### Price tolerances and the skew

Two measures, both of honest quotes, since the development trading server logged what the venues sent:

- **Observers.** `derive/quotes.py` reads, for every logged quote, each vantage point's newest book of the quote's
  source stamped at or before the quote's effective time, a change below an unchanged top counting as the same book
  freshly stamped, on either of Coinbase's hosts for `coinbase` since the engine keeps the later-stamped of a source's
  quotes, and records the distance between the logged mid and that book's mid. An observer whose newest book is more
  than 5 seconds older than the quote had no view of it and is counted apart. It also recomputes the engine's index at
  each command's stamp, from the log's quotes as the engine stores them (`crates/core/src/marks.rs`: a source's quote
  replaced only by one stamped at or after it) and from the observer's books.
- **References.** `derive/references.py` reads, for every logged quote, its source's published trades within 1, 2, 5,
  10 and 30 seconds of its effective time, the one-minute candle they make and, for Kraken, its own saved candle, and
  records how far the quote sits outside the range (zero inside it), whether the window held no trade, the room the
  range leaves a skewed quote, and the quote's signed distance from the window's mean trade. For the hourly fill test
  it takes the logged index at every command's stamp, its distance from the mean of both venues' trades within each
  window, and that distance signed by the index's move over the 5 seconds before.

Hours are split by their Parkinson volatility against the rogue-operator study's year of hourly candles: the calm
half and the top 1%. A rule's tolerance must exceed the largest honest distance it sees, or an honest quote fails a
vote; the room a skew gets is that tolerance plus the range's far edge. The fill test's bound is the honest hours'
mean of the direction-signed distance plus 3.96 standard deviations of an hour's statistic, one false failure a year
across the three markets: the spread of the honest hourly means and the sampling noise of an hour's launch fills
(5,541 on BTC-USD, 2,486 on ETH-USD, 627 on SOL-USD, from the rogue-operator study's fill sizes), at most 360 of them
counted as independent, those 10 seconds apart.

`model/skew.py` prices a skew of `s` bps two ways: skimming every client fill of the class by `s` (an upper bound,
since it needs each order's direction, which a signer writing its own log has), and the signer's own round trips,
`2s` each less the first spread band on both fills and the 10% profit fee, each held 15 minutes, the launch fee
curve's base, on positions at each market's exposure cap and together at most the $61M total cap, 96 cycles a day for
a market open around the clock. At stress level 2, each fill pays the level's 10 bps and four times its size spread,
as the engine charges it.

## Data and sources

- **The venues, from two vantage points.** `fetch/record_venues.py` records Coinbase's and Kraken's books, trades and
  clocks for BTC-USD, ETH-USD and SOL-USD on the channels the trading server reads: Coinbase Advanced Trade's
  `level2`, Coinbase Exchange's `level2_batch` and Kraken's v2 `book` at depth 10. It writes the top of book each time
  it changes, and the stamp of an update that leaves the top standing at most once a second, both stamped with the
  venue's time and the recording machine's clock, every trade, and the venue's clock from heartbeats and pings. It
  checks Kraken's checksum and Coinbase's sequence numbers as the trading server's adapters do, reconnects when either
  fails, and closes each hour's file whole when stopped. It runs from 2026-12-14 17:09 UTC at two vantage points, in
  the United Kingdom and in Poland (an OVH server whose clock NTP holds within a millisecond). Lines that leave the top
  standing are recorded from 18:29 UTC. Two more, in the United States and Asia, wait on a cloud account.
- **The trading server's log.** A development trading server built from `main` at `e76e932c7` prices the same
  markets from the live venues, connected as production connects (`fetch/node_config.py`), and logs each quote it
  takes as a `Prices` command. It runs beside the recording, and each finished segment's quotes are kept and the
  segment removed, so a week fits the recording machine.
- **The venues' published trades.** `fetch/history.py` pulls every Coinbase Exchange and Kraken trade of each recorded
  hour through the rogue-operator study's checked pulls, an hour at a time as the recording goes. Coinbase Advanced
  Trade and Exchange report the same trades. `fetch/kraken_ohlc.py` saves Kraken's one-minute candles every six hours.
- **The chain.** `chain/measure.py`, `chain/src/RangeProbe.sol` and `chain/checkpoint.py`, from a staging key, on
  Arbitrum Sepolia (`data/derived/chain_measure.json` and `chain_checkpoint.json` hold every transaction); Arbitrum One
  read through ArbGasInfo and NodeInterface, read-only. The ML-DSA-65 check's gas is the hybrid vault's recorded
  snapshot, 1,811,340 gas in the call against 137,726 for the ECDSA post in `contracts/test/Checkpoints.t.sol`'s trace.
- **The replay at launch scale.** `sequencer::recovery_scale::bench::replay_bench` on this release, 100,000 accounts,
  an hour of launch flow (623,978 commands) and an hour of ten times it (923,569), each replayed twice, and the launch
  hour once more checking every seal on four threads (`data/derived/replay_bench.json`).
- **Flow, house and vault.** The cap calibration's flow (`research/cap-calibration/data/derived/`), its reference
  venue's daily withdrawals and USDC, the launch-cap study's distributions, and the production genesis's caps,
  spreads, stress levels and price rules (`config/production-genesis.toml`).

## Limits

- **The recording is hours, not yet a week, and two vantage points, not yet four.** Both vantage points see the
  venues' books at the venues' own stamps, so the distances they measure are near identical; the further regions test
  the same. The fill test's bound rests on two hours' spread.
- **No non-crypto class is measured yet.** FX, index, commodity and equity tolerances need the vendors' quote
  histories (Massive, TraderMade, Alpaca), one key each, which this machine does not hold yet; the interim tolerances
  stand for them, and the hourly test does not cover them.
- **Outage and congestion rates are estimates** but for the sequencer's. Real watchers may share hosting, software and
  providers in ways the model does not see; the shared-provider rows show what that costs.
- **The window model leaves out** a sequencer that censors watchers, an attacker that can cause a sequencer outage or
  congestion, and watchers' software faults.
- **The hold costs rest on a guessed flow loss.** Nothing measures how much of its flow the house loses while
  withdrawals are held; the tables span a tenth to half.
- **The vote model is static.** Turnout, the owner's share, MONKEY's depth and its fall after a theft are inputs, not
  data, and a bribe market may price votes otherwise than a voter's own expected loss.
- **The fill test's momentum rule is one honest flow.** Clients who fade moves, or trade on news, bias the
  direction-signed mean otherwise; the test's bound needs the live fills' own honest history once they exist.
- **The skew's skimming figure is a bound,** and its round trips leave out the toxicity score's add-on and the
  exposure clients' own positions take of the caps.
- **The reference venue's withdrawals** come from ten days after its launch, at higher churn than a mature book.
- **A v3 checkpoint's cost is built from parts:** the measured ECDSA post, the hybrid check's recorded gas and the
  measured slot cost; no v3 vault exists to post to yet.

## Re-running

From a virtualenv outside the repository (Python 3.12 or newer), in this directory:

```sh
python3 -m venv /tmp/watcher-venv && /tmp/watcher-venv/bin/pip install -r requirements.txt
/tmp/watcher-venv/bin/python -I -m pytest tests          # the models on hand-worked cases
/tmp/watcher-venv/bin/python -I run.py all               # every stage, then results/
```

`run.py all` reads only the committed `data/derived/` and the other studies' committed data, needs no network, and
takes about thirteen minutes, most of it the window's Monte Carlo; a second run writes the same files.
`results/proposal.toml` is kept by hand, and the tests hold its values to the stages'.

To rebuild the data:

```sh
# At each vantage point, for a week or more, and the trading server beside one of them:
python -I fetch/record_venues.py data/raw/<vantage point> 777600
while :; do python -I fetch/kraken_ohlc.py data/raw/<vantage point>/ohlc; sleep 21600; done
python -I fetch/node_config.py ../../config/dev.toml data/raw/node/config.toml data/raw/node/data
engine run --config data/raw/node/config.toml
# Each closed hour, or once the recording ends:
python -I fetch/history.py data/raw <first hour YYYYmmddHH> <last hour YYYYmmddHH>
python -I derive/quotes.py data/raw/node/data/log data/derived local=data/raw/local ovh=data/raw/ovh
python -I derive/references.py data/raw/node/data/log data/raw data/derived
# The chain, from a funded Arbitrum Sepolia key, with staging's mock USDC and timelock for the vault:
python -I chain/measure.py data/raw/chain/measure.json <mnemonic file> <index>
python -I chain/checkpoint.py data/raw/chain/checkpoint.json <mnemonic file> <index> <usdc> <timelock>
python -I derive/chain.py data/raw/chain/measure.json data/raw/node/data/log data/derived/chain_measure.json
# The replay at launch scale, from the repository's root, then here:
REPLAY_BENCH_DIR=<launch dir> REPLAY_BENCH_RUNS=2 cargo test -p engine-node --lib \
  sequencer::recovery_scale::bench::replay_bench -- --ignored --nocapture
REPLAY_BENCH_DIR=<launch dir> REPLAY_BENCH_SEALS=every RECOVERY_REPLAY_WORKERS=4 cargo test -p engine-node --lib \
  sequencer::recovery_scale::bench::replay_bench -- --ignored --nocapture
REPLAY_BENCH_DIR=<ten times dir> REPLAY_BENCH_MULTIPLE=10 REPLAY_BENCH_RUNS=2 cargo test -p engine-node --lib \
  sequencer::recovery_scale::bench::replay_bench -- --ignored --nocapture
python -I derive/replay.py data/derived/replay_bench.json launch=<launch output> \
  launch_every_seal=<every-seal output> 10x=<ten times output>
```

Raw data goes to `data/raw/`, which is gitignored. The models are in [`model/`](model), their tests in
[`tests/`](tests), and every result in [`results/`](results).

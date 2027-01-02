<!-- prose-check -->
# Watcher calibration

This study sets the values that the paid watchers leave to evidence. A watcher checks each
checkpoint that the trading server posts, and challenges a false one. The study sets these values:

- the challenge window, and the cap on what is paid against young checkpoints;
- each asset class's price tolerance;
- the challenge bonds;
- the self-bond that rewards paid only from slashed collateral need;
- the staker vote's rules.

Its proposal is in [`results/proposal.toml`](results/proposal.toml).

- [Results](#results)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

The study's main results are these:

- **The window.** Two independent watchers can each run on their own host, read and post through
  three chain providers, and take market data by a path of their own. Such watchers let a false
  checkpoint go unchallenged for a 60-minute window in 3 of 2,000,000 simulated proof or replay
  attacks, and in 4 of 2,000,000 price attacks. Almost all of those misses have both hosts down at
  once. The 60-minute window stands.
- **What fails the window: shared paths.** Two watchers on one chain provider miss 24% of attacks
  timed to its outage. Two that check prices against one shared market data path miss 13.7% of
  price attacks timed to its outage.
- **Where the classes stand.** The FX, index, commodity and equity watchers share that path at
  launch, since they take the trading server's own vendors. For those classes, the tail take is the
  whole cap.
- **The cap.** The study keeps the interim cap of 10% of the vault's USDC a day until every class's
  watchers take market data apart from those vendors. It then raises the cap to 33%.
- **What fails the window: a skewed quote.** The second failure is a quote skewed during its own
  venue's outage, which the owner decided stays inconclusive. Its challenge lands but cannot strike,
  so no data path per watcher closes it. The window's price rows therefore overstate the protection
  for such quotes.
- **What the cap holds.** On the reference venue's days, the cap holds 64% of honest withdrawal
  dollars for a day at 10%, and 15% at 33%.
- **A per-quote tolerance.** A per-quote tolerance cannot limit what a signer writing its own quotes
  takes. Tolerances are in basis points (bps), each one hundredth of one percent. At the interim 25
  bps on crypto, the signer skims $43.9M a day from client fills at launch flow. At the per-quote
  rule that the recording supports, trades within 30 seconds and 15 bps, it still skims $40.2M.
- **What sets that tolerance.** The largest honest distances came from venue halts. Before Coinbase
  stopped trading on 2026-12-19, its last SOL-USD book sat 14.9 bps outside its last trades.
- **A signed average.** A test that averages the index's distance, signed against each client, fails
  too. The signer's own favourable fills cancel its skim.
- **The proposed test.** The study proposes an hourly test of the distance's size, weighted by
  notional, which no fill can offset. It measures each fill against both venues' trades within 5
  seconds. Its bound rises with the hour's volatility, since the honest distance widens as the price
  moves faster.
- **Where the test binds.** At launch spreads, the test binds in the calmest 95% of hours on BTC-USD
  and ETH-USD. On SOL-USD, it binds in the calmest 80% of hours, at the first spread band of 2.6 bps
  that the production genesis sets.
- **What a signer takes under it.** Across a year's hours, the signer takes $11.9M a day at launch
  flow, against $154M under the per-quote rule. Of that, $2.4M comes from the hours where the test
  binds, and $9.5M from the most volatile hours, where it does not.
- **The most volatile hours.** In those hours, the signer's break-even fills dilute the hour for
  nothing, so its skew reaches the per-quote room. A wider first spread in those hours, such as
  stress level 1's, would make the test bind. That choice is open for the owner.
- **What the other classes wait on.** The FX, index, commodity and equity tolerances wait on a log
  of the trading server's quotes beside the vendors' histories.
- **Bonds.** A price challenge of an honest checkpoint holds withdrawals for its 24-hour vote. At a
  tenth of the house's flow lost, it costs the house $76k to $609k of distributions, against an
  interim bond of $25k.
- **The proposed bonds.** The study proposes $100k for price, $50k for replay and $5,000 for
  availability. Each doubles after a loss, to at most 8 times. 80% of an inconclusive challenge's
  bond is forfeited, the share that covers the house's loss over its hold. Then $1M of lost bonds
  holds withdrawals for 102 hours, and $10M for 449 hours.
- **Rewards.** A watcher of every class costs $15,550 a year with the proposed bonds' capital. Paid
  only from collateral slashed in the dispute, it breaks even at a reward of $46,650 a fault if
  three watchers race one provable fault a year. It never breaks even if faults never happen.
- **Who pays the launch's watchers.** The first operator has no self-bond, so the operator funds the
  launch's watchers. It runs its own and pays for two independent of it, each holding the capital to
  challenge after a bond-inflation attack, $209,400 a year in all.
- **The vote with the owner.** Suppose that the owner holds 51% of the stake and votes on every
  challenge. Keeping a false checkpoint then means bribing every other staker, and staking the new
  MONKEY that tips the vote.
- **What a bribe costs.** These costs assume the owner's 51% and its vote on every challenge. If the
  bribed stakers count MONKEY's fall, keeping a false checkpoint costs more than the launch vault
  once $292M is staked. If each sells its vote for its own slash risk, it costs more only once $5.0B
  is staked.
- **The vote without the owner.** Without the owner's share, a vote whose honest turnout misses the
  20% quorum keeps a false checkpoint for nothing.
- **The majority rule.** A two-thirds majority lowers the weight that keeps a false checkpoint, so
  the simple majority stands.

## Results

[`results/report.md`](results/report.md) holds every table, and the figures below come from it or
the CSV and JSON files beside it. Launch flow is the cap calibration's client flow
(`model/flow.py`), and 10x ten times it.

The launch vault holds $75.9M of USDC. That is the $30.5M
liquidity floor and $45.4M of client balances. The client balances are the USDC that the cap
calibration's reference venue held at the flow that study carries over. At 10x the vault holds
$484M.

### Chain limits and costs

These figures were measured on Arbitrum Sepolia on 2026-12-14 in two ways. The study published
real log lines through a probe contract that extends the command prefix as the trading server does
(`chain/measure.py`). It also posted signed checkpoints to the repository's `Vault` deployed there
(`chain/checkpoint.py`). The costs are priced at Arbitrum One's prices, read the same hour.

That run published each line with the log's `"entry":"command"` envelope, about 18 bytes a command
more than the engine's command identity covers. Its prefix check compared the probe with this
study's own hash. The probe takes the bare commands, and `tests/command_vector.json` holds
`prefix_over` to the engine's own prefix over them.

The figures below are that run's. Bare commands are about 18 bytes shorter, so the run overstates a
range's calldata by about 2% at 800 bytes a command. The vector comes from `engine-node`'s
`command_digest` and `extend_command_prefix` over `data/derived/log_entries.jsonl.gz`, each line
parsed as a `CommandEntry`. A new sample needs it computed again the same way.

- **Transaction size.** The sequencer included a transaction carrying 94,884 bytes of calldata and
  silently dropped ones of 95,972, 99,780 and 109,572 bytes. The RPC endpoint accepted each, and
  none was ever included. A publication transaction carries at most about 94 KB.
- **Gas.** A transaction's gas limit is 32 million and the chain sustains 7 million gas a second.
  Publishing costs 17.8 gas a byte of calldata to execute, with 20,877 gas a transaction.
- **Posting to Ethereum.** Arbitrum One charges a further 0.86 gas a byte, and 2,515 a transaction,
  for posting the data to Ethereum. That is at the day's Ethereum base fee estimate of 0.006 gwei.
- **Storage and checkpoints.** A fresh storage slot costs 22,450 gas. An ECDSA checkpoint post with
  a parent used 141,294 gas, and the first post used 174,907.

| What | Transactions | Gas | At the study's prices | At 100 times them |
|---|---|---|---|---|
| A range of 1,000 commands of 800 bytes | 10 | 16.6M | $0.48 | $48 |
| A range of 1 MB | 12 | 20.8M | $0.60 | $60 |
| A 20-minute checkpoint interval at launch flow | 969 | 1.74B | $50 | $5,002 |
| A 20-minute interval at 10x flow | 2,928 | 5.24B | $151 | $15,120 |
| Checkpoint v2, ECDSA, measured | 1 | 144k | $0.004 | $0.42 |
| Checkpoint v3, hybrid (ECDSA and ML-DSA-65) | 1 | 1.93M | $0.06 | $5.58 |

Prices are at Arbitrum One's base fee of 0.02 gwei and ETH at $1,441. A whole interval takes 248
seconds of the whole chain's sustained capacity at launch flow, and 749 seconds at 10x. Publishing
whole intervals is therefore not practical. Points through the interval that limit a challenged
range to 1,000 commands or 1 MB are practical.

The publication's gas, under a dollar a range at the study's prices, is no floor that matters for
the bonds. A v3 hybrid checkpoint is the measured ECDSA post, the ML-DSA-65 check, its signature's
calldata and four fresh storage slots.

The check is 1,640,001 gas, the hybrid vault's recorded first post less an ECDSA first post. That is
85% of the v3 post's gas. Posted every 20 minutes, the checkpoint costs about $4 a day at the
study's prices.

### The window and the cap

The Monte Carlo (`model/window.py`) races each attack against every watcher's first moment of seeing
the chain and posting to it. The table gives the chance that no challenge lands within the window,
at launch flow. Unless a row says otherwise, each setting has two watchers, each on three providers.

| Watchers | Fault | Timing | 10 min | 30 min | 60 min | 120 min | 240 min |
|---|---|---|---|---|---|---|---|
| 2 | proof or replay | random | 3.0e-06 | 2.0e-06 | 1.5e-06 | 1.0e-06 | 0 |
| 2 | proof or replay | at a provider's outage | 0 | 0 | 0 | 0 | 0 |
| 2 | price, a data path each | random | 5.0e-06 | 2.5e-06 | 2.0e-06 | 1.5e-06 | 0 |
| 2 | price, a data path each | at a provider's outage | 0 | 0 | 0 | 0 | 0 |
| 2 | price, one shared data path | random | 5.5e-04 | 3.1e-04 | 1.6e-04 | 5.9e-05 | 1.7e-05 |
| 2 | price, one shared data path | at its outage | 76.3% | 34.3% | 13.7% | 3.6% | 0.60% |
| 1 | proof or replay | random | 0.15% | 0.14% | 0.13% | 0.10% | 0.07% |
| 2, a provider each | proof or replay | at a provider's outage | 0.13% | 0.07% | 0.03% | 2.5e-05 | 0 |
| 2, one shared provider | proof or replay | at its outage | 86.9% | 50.1% | 24.4% | 8.2% | 1.9% |

- **Two independent watchers make the window's length nearly irrelevant for proofs and replays.**
  Their misses, 3 in 2,000,000 at 60 minutes, come almost entirely from both hosts being down at
  once. By the estimate, each host is down about 14 hours a year, mostly through faults that need a
  person.
- **A sequencer outage.** A sequencer outage can start in the seconds before a challenge lands and
  outlast the window. That adds about 2 in 10,000,000 for each 10 seconds that a challenge takes.
  The rate comes from the sequencer's recorded rate of under one outage a year, three in four of
  them longer than an hour.
- **An availability fault.** An availability fault waits 5 minutes for the range to be served, and
  misses 9 in 1,000,000 at 60 minutes.
- **A price fault waits on the market data.** A watcher judges a quote against the venue's or
  vendor's data. If every watcher takes that data by the same path, an outage of it blinds them
  together. An attacker that sees the outage start posts then.
- **What a shared path costs.** 13.7% of such attacks outlast a 60-minute window, and the 99.9th
  percentile take is the whole cap at every window up to 4 hours. More watchers do not help.
- **A path of its own.** A watcher that records the venues' feeds itself, as
  `fetch/record_venues.py` does, has a path of its own. The misses then fall to 4 in 2,000,000 at 60
  minutes, beside a proof's 3.
- **The vote's trades.** The published trades that a voter checks are fetched during the vote's 24
  hours, so their outage delays no challenge.
- **Which classes have a path of their own.** A path of a watcher's own is possible for crypto,
  whose venues a watcher can record. The other classes' watchers would take the trading server's
  vendors, a shared path, until each has a source apart from them.
- **A quote logged while its venue is down stays inconclusive, as the owner decided.** It has no
  reference trade, so a vote on it ends inconclusive however soon the challenge lands. No rule fails
  a quote for sitting in a gap in its source's published trades.
- **A rule on gaps would fail honest quotes.** Three venue halts fell in the recording: Coinbase's
  of 2 hours 9 minutes, and Kraken's of 23 and 5 minutes. Outside them, Kraken's longest gap between
  published trades was 110.6 seconds (ETH-USD), and Coinbase's 69.7 seconds (SOL-USD). A rule
  failing quotes in gaps of a minute or more would therefore fail honest quotes. A venue that keeps
  its book up while it stops matching would fail more.
- **What the signer can do.** A signer can therefore skew a quote that its venue's outage hides. The
  window's price rows count a challenge that lands within the window as stopping the attack. A
  challenge of such a quote lands and cannot strike, so for these quotes the rows overstate the
  protection.
- **A watcher's independence is what counts.** Watchers that share one chain provider are blind
  together while it is down, and an attacker that reads the provider's status page posts as its
  outage starts. Each watcher failing over across three providers removes that. The same holds for
  hosting.
- **The replay never limits detection.** At launch scale the replay ran at 25,091 commands a second
  on launch flow's log, and 14,577 on ten times it, against the log's 87 and 263. A watcher back
  from an hour's outage therefore replays it in 13 seconds at launch flow, and 65 at 10x. At a fifth
  of those rates, the results do not change.
- **The other delays** are estimates, all short beside the window. A watcher polls the vault at
  least every 15 seconds. The signed stream or the archive's tail lags by a median second. A
  challenge takes a median 2 seconds to be included, and 60 seconds in congestion.
- **The cap limits the take only if every watcher misses.** Take two watchers on three providers
  each, a 60-minute window and a 33% cap. The mean take per attack is $38 for a proof or replay
  fault, and $50 for a price fault with a data path each, against $3,905 with one shared path.
- **The tail take.** The 99.9th percentile take is zero for each. Timed to the shared path's outage
  it is the whole cap, $25.0M. So it is with one watcher, $7.6M at 10% and $25.0M at 33%.
- **The cap holds honest withdrawals.** Past the cap, a payment waits until its checkpoint is a day
  old. On the reference venue's ten full days, withdrawals were 10% to 73% of the launch vault a
  day:

| Cap a day | Days it binds | Withdrawn dollars that wait a day |
|---|---|---|
| 10% | 9 of 10 | 64% |
| 20% | 8 of 10 | 32% |
| 33% | 2 of 10 | 15% |
| 50% | 1 of 10 | 9% |

The stated bound is that the attacker's 99.9th percentile take is zero, for an attack timed to the
worst moment it can observe. Two watchers on three providers each, each taking market data by a path
of its own, meet it at every window tried. That holds for proofs, replays, availability and prices.

The window stays at 60 minutes, since it costs each withdrawal an hour and outlasts the shortest
sequencer outage on record. The bound fails in two places.

- **A shared market data path.** The vendor-quoted classes share one at launch. A price attack timed
  to the vendor's outage takes the whole cap at the 99.9th percentile, $7.6M at 10% and $25.0M at
  33%.
- **A quote skewed during its own venue's outage.** Its challenge lands but stays inconclusive, as
  the owner decided.

The cap therefore stays at 10% until those classes' watchers each have a source apart from the
trading server's vendors. That is a second subscription each, at about $100 a month a vendor. The
cap then rises to 33%, which the reference venue's withdrawals reached on two days in ten.

No window covers two cases. An Arbitrum sequencer that censors watchers, whose forced inclusion
through Ethereum takes about a day, defeats any window shorter than that. A false checkpoint that
survives its window and every challenge can be paid in full once it is a day old.

### Price tolerances

These tables rest on every hour recorded, 217 hours from 17:00 UTC on 2026-12-14 to 18:00 UTC on
2026-12-23, including the weekend of 19 and 20 December. The recording ran two days past its
planned week, and the study takes all of it, since each volatility stratum's bound needs hours of
its own. The observers' tables use the 92,489,138 crypto quotes that the trading server logged from
17:09 UTC. The published-trade rules use every hour's trades.

**An observer's view of a venue.** Both vantage points read the venues' books at the venues' own
stamps, so they agree closely with each other and with the development trading server. Their
distance from its logged quotes, in bps:

| Market | Source | Median | 99th | 99.99th | Largest, either vantage point |
|---|---|---|---|---|---|
| BTC-USD | Coinbase | 0.01 | 0.65 to 0.66 | 5.36 to 5.47 | 33.78 |
| BTC-USD | Kraken | 0.01 | 1.04 | 3.81 to 3.93 | 23.93 |
| ETH-USD | Coinbase | 0.01 | 0.85 to 0.87 | 5.45 to 5.48 | 49.65 |
| ETH-USD | Kraken | 0.01 | 0.69 | 3.79 to 3.86 | more than 100 |
| SOL-USD | Coinbase | 0.01 | 1.66 to 1.67 | 6.10 to 6.13 | 32.92 |
| SOL-USD | Kraken | 0.01 | 0.86 | 2.74 to 2.80 | 16.78 |

Between 56% and 70% of the quotes match the observer's book exactly. The tails come from books that
the venue stamps in the same millisecond, where an observer cannot tell which the trading server
took. They also come from quiet books that the trading server re-dated at a ping.

A sell order that swept Kraken's ETH-USD book at 14:00:25 UTC on 2026-12-20 shows the extreme. The
trading server logged books from the middle of the sweep. They sat more than 100 bps from the last
book that Kraken stamped in that millisecond.

The index recomputed at each command's timestamp, by the engine's rule, sits up to 48.6 bps from
the log's on BTC-USD, 61.7 on ETH-USD and 36.1 on SOL-USD. This is because it also carries the gap
between the trading server's clock and the venues'. A watcher's recording is evidence for the
watcher, which challenges on it, but not for a vote, since no voter can fetch it afterwards.

**What a voter can check: the venues' published trades.** Each logged quote's largest distance
outside its source's trade range within each window, in bps, and how often the window held no trade:

| Rule | Largest outside, BTC / ETH / SOL | Empty windows, worst market and source | Median room, worst |
|---|---|---|---|
| Trades within 2 s | 10.77 / 15.22 / 17.18 | 33.6% (SOL-USD, Kraken) | 1.80 |
| Trades within 10 s | 5.17 / 15.42 / 16.60 | 1.36% (SOL-USD, Kraken) | 4.37 |
| Trades within 30 s | 5.80 / 12.30 / 14.94 | 0.08% (SOL-USD, Kraken) | 7.88 |
| The one-minute candle from trades | 8.31 / 16.10 / 24.91 | 0.08% (SOL-USD, Kraken) | 8.24 |

- **Short windows are too short for Kraken.** Kraken trades a tenth as often as Coinbase. Within 2
  seconds of a quote, it printed no trade for 31% of ETH-USD quotes and 34% of SOL-USD's, and a
  vote on each would end inconclusive. Within 10 seconds, 1.35% and 1.36% of the windows were
  empty, more than the 1% that the study allows.
- **The rule with the least room is trades within 30 seconds,** among the rules that leave at most
  1% of windows empty. Its tolerance is 15 bps, the largest honest distance outside its range
  rounded up. A skewed quote then passes anywhere up to 15 bps past the far edge of the window's
  trades, 22.9 bps from the venues' price at the median.
- **The halts set the tolerance.** Coinbase stopped trading every market from 16:04:51 to 18:13:49
  UTC on 2026-12-19, and SOL-USD until 18:37:19. Its last SOL-USD book before the halt sat 14.9 bps
  above its last trades. The trading server logged that book again and again during the halt, under
  the book's own timestamp.
- **Outside the halts.** A halt is a gap of five minutes or more between a venue's published
  trades. In the hours without a halt, the largest honest distance was 12.3 bps (ETH-USD, Kraken),
  which would give a tolerance of 13 bps (`report.md`).
- **Kraken's own published candles** are saved every six hours, since its endpoint serves only the
  newest twelve hours. They cover every recorded minute. A logged Kraken quote sat up to 31.7 bps
  outside its minute's published candle (SOL-USD).
- **Halts in the published trades.** Kraken stopped trading every market from 08:16 to 08:39 UTC on
  2026-12-15, and from 08:16 to 08:21 UTC on 2026-12-17. Outside the three halts, the longest gap
  between published trades was 110.6 seconds (Kraken, ETH-USD), and Coinbase's 69.7 seconds
  (SOL-USD).

**The hourly fill test.** The test takes the timestamp of each logged command as a fill's moment.
At that moment, it takes the index's distance from the mean of both venues' trades within 5
seconds.

- **Its window.** The test uses the shortest window that holds a trade for all but 1% of each
  market's timestamps. Within 2 seconds, 2.0% of SOL-USD's timestamps had none. A timestamp whose
  window holds no trade is left out of its hour.
- **The honest distance.** Its standard deviation is 1.67 bps on BTC-USD, 2.05 on ETH-USD and 1.89
  on SOL-USD. Its size averages 0.93, 1.07 and 1.15 bps over the honest hours.
- **What the test measures.** The test takes that size over an hour's fills, weighted by notional. A
  skew in either direction raises it, and the signer's own fills cannot offset its skim of clients.
- **Fills of unequal size** count as fewer. At launch flow, an hour's fills are worth 182 equal,
  independent ones on BTC-USD, 113 on ETH-USD and 20 on SOL-USD.
- **The bound rises with volatility.** The distance widens as the price moves faster, so each
  volatility stratum's hours set a bound of their own. Each bound is set at one honest failure a
  year across the three markets' hours, from the spread of the stratum's honest hourly means and
  each hour's sampling noise.

Strata are numbered from 0, the calm half of the year's hours by volatility, to 4, the top 1%. The
bound of each stratum at launch flow, in bps, with the hours recorded in it:

| Market | 0, calm half | 1, next 30% | 2, next 15% | 3, next 4% | 4, top 1% |
|---|---|---|---|---|---|
| BTC-USD | 1.08 (31 h) | 1.37 (79 h) | 1.86 (66 h) | 2.40 (33 h) | none (7 h) |
| ETH-USD | 1.44 (56 h) | 1.66 (89 h) | 2.34 (51 h) | 3.20 (17 h) | none (3 h) |
| SOL-USD | 1.99 (82 h) | 2.35 (84 h) | 3.42 (36 h) | 4.83 (14 h) | none (0 h) |

- **The recorded hours were volatile.** Only 31 of BTC-USD's 216 hours fell in the calm half of the
  year's hours, against 108 at the year's mix.
- **One hour has no stratum.** In the 17:00 UTC hour on 2026-12-19, Coinbase printed no trade, so
  the hour has no volatility. With one venue quoting, the index had no price, and the hour holds no
  fills.
- **The top 1% has no bound.** Its hours are too few to set one, so a test in those hours would fail
  honest checkpoints at an unknown rate. Its hours are untested until enough are recorded.

### Bonds

Each kind of challenge holds an honest checkpoint for a time of its own (`model/holds.py`):

- **Availability:** 54 seconds. The trading server answers a challenge by publishing the range, 1.1
  MB of calldata, in 12 transactions one after another.
- **Price:** 24 hours, the commit and reveal windows, whatever the outcome.
- **Replay:** 15.1 hours. A 104,400-command interval, 20 minutes at launch flow, takes 17 halvings.
  The griefer takes each of its own moves to the 30-minute deadline, the honest defender answers in
  2 minutes, and the last step's proof takes 6 hours.

At launch flow, withdrawals during a hold wait half its length on average. Over a price hold on the
reference venue's median day, $16.4M of withdrawals wait, which at 10% a year is worth $2,240. The
house also loses part of its distributions while withdrawals are held. The launch-cap study's
distributions run from $756k a day (tier 0, target flow) to $6.09M (tier 3, current flow):

| Kind | Flow lost while held | House's loss over one hold | Interim bond | Proposed bond |
|---|---|---|---|---|
| Price | 10% | $76k to $609k | $25k | $100k |
| Price | 25% | $189k to $1.52M | $25k | $100k |
| Replay | 10% | $47k to $382k | $25k | $50k |
| Replay | 25% | $119k to $956k | $25k | $50k |
| Availability | 25% | $118 to $951 | $5k | $5k |

Each proposed bond covers the house's loss over one hold at the low distributions and a tenth of
flow lost. Doubling after each lost challenge then prices a sustained hold. The longest hold each
budget buys is the longer of two searches. One tries every count of each kind with no bond halving.
The other lets each kind's bond halve after a quiet month, picking at each step the challenge that
costs least an hour, which stretches the longest holds by about 1%:

| Bonds | Largest multiple | Held with $1M | With $10M | With $100M |
|---|---|---|---|---|
| Interim | no limit | 165 h | 298 h | 415 h |
| Interim | 8 | 189 h | 1,269 h | 12,118 h |
| Proposed | no limit | 102 h | 234 h | 352 h |
| Proposed | 8 | 102 h | 449 h | 3,883 h |
| Proposed | 4 | 108 h | 786 h | 7,656 h |
| Proposed | 2 | 160 h | 1,534 h | 15,254 h |
| Proposed, every vote inconclusive | 8 | 117 h | 458 h | 3,899 h |
| Proposed, 20% forfeit, every vote inconclusive | 8 | 207 h | 1,557 h | 15,054 h |

- **Unlimited doubling prices griefing out but lets an attacker price out honest challengers.**
  Raising the proposed price bond 32 times costs $2.48M in inconclusive challenges, after which an
  honest watcher challenging a false checkpoint must post $3.2M within the window. Capping the
  multiple at 8 keeps the most that an honest challenger posts at $800k for price, $400k for replay
  and $40k for availability. Every watcher that the window relies on must hold that.
- **Past the multiple's cap.** Past the cap of 8 on the multiple, griefing becomes linear. It is
  cheapest through replay challenges, at $400k a 15-hour hold, about $637k a day. A cap of 4 halves
  the capital that each watcher must hold, and lets $10M hold withdrawals for 786 hours instead of
  449 hours.
- **At a 20% forfeit, an inconclusive challenge is the cheapest hold. At 80%, it costs about what a
  lost one does.** A price challenge naming a quote whose reference window holds no trade ends
  inconclusive.
- **The forfeit's effect.** At the proposed bonds and a multiple of 8, $10M of inconclusive
  challenges holds withdrawals for 1,557 hours at the interim 20% forfeit. It holds them for 458
  hours at the proposed 80%, against 449 hours for lost ones.
- **What 80% covers.** A forfeit of 80%, $80k of the price bond, covers the house's $76k loss over
  one 24-hour hold at the low distributions, as each bond covers its kind's.
- **The cost to an honest watcher.** The cost falls on an honest watcher too. One that challenges a
  false quote in a window with no trade forfeits 80% of its bond. The signer therefore gains by
  skewing quotes there, at most 0.08% of quotes under the proposed rule, which the owner leaves
  inconclusive.
- **A patient griefer** waits out each 30-day halving. Through an inconclusive challenge at the
  proposed price bond, it holds withdrawals one day a month for $80k, which is 292 hours a year for
  $973k.
- **The interval's length moves the replay hold.** The replay bench's hour of launch flow held 173
  commands a second, against the runbook's 87. At that rate a 20-minute interval takes 18 halvings,
  and holds 15.6 hours. That costs the house $49k at the low distributions and a tenth of flow lost,
  still under the proposed replay bond.

### Watchers' rewards

A watcher earns only from collateral slashed in the dispute it wins (`model/watchers.py`). That
collateral is the half of the struck member's self-bond that is not burned, a losing defender's
bond, and a price dispute's losing bonds and voters' slash. Its costs, from the rewards decision's
estimates, are these:

- a server at $150 to $300 a month, and chain providers at $50;
- Massive, TraderMade and Alpaca at $100 a month each, for the non-crypto classes;
- its bonds' capital at 5% a year, one challenge of each kind at the proposed bonds, $155,000.

That is $10,150 a year for a crypto-only watcher, and $15,550 for one of every class.

The deployment burns half of every slashed self-bond, and the prover collects the other half. The
model counts the whole self-bond as the reward, so the table's last column is twice the model's
figure.

| Watcher | Faults a year | Watchers racing | Break-even reward a fault | Self-bond at $0.01 a MONKEY |
|---|---|---|---|---|
| Every class | 0 | any | never | never |
| Every class | 0.1 | 3 | $466k | 93.3M MONKEY |
| Every class | 1 | 3 | $46.7k | 9.3M MONKEY |
| Every class | 1 | 10 | $156k | 31.1M MONKEY |
| Crypto only | 1 | 3 | $30.5k | 6.1M MONKEY |

- Take a rotation member at the minimum self-bond, 0.1% of MONKEY's maximum supply or 5.26M MONKEY.
  The bond pays a watcher of every class racing two others at one fault a year once MONKEY is worth
  $0.018. It pays at a fault a decade once MONKEY is worth $0.18.
- The first operator has no self-bond, so a fault it signs pays its prover nothing, and with no
  faults no watcher earns. The operator therefore funds the launch's watchers. The window's bound
  needs two that it does not control, since its own watcher counts for nothing against an attack it
  makes.
- An attacker can raise the bonds to the cap with lost challenges before it attacks. Each watcher
  that the window relies on therefore holds the capital to challenge at the cap's multiple of every
  bond.
- At 8 times, that capital is $1.24M, or $69,800 a year a watcher with its other costs. That is
  $209,400 a year for the operator's own watcher and the two independent ones. At a cap of 4 times
  it is $116,400, and at 2 times $69,900.
- A manufactured fault takes only what its dispute slashes. A thief holding a member's key that
  proves the member's fault collects the half of the member's self-bond that is not burned. The
  operator proving its own fault collects nothing. No reserve pays rewards, so no reserve cap or
  per-close credit is needed.

### The vote

The vote resolves a price challenge with more than half of the revealed weight, provided that it
reaches 20% of all stake (`model/vote.py`). A vote without quorum ends the hold, which keeps the
challenged checkpoint. Weight is stake at the block before the challenge, so an attacker buys or
bribes it beforehand.

Bought stake is new MONKEY bought over the weeks before. Buying raises the price linearly against a
depth, the dollars of buying that would double MONKEY's price. The 28-day cooldown then locks the
bought stake while MONKEY falls once the theft is public.

A bribed voter who would have voted honestly counts twice, its vote leaving the honest side. A
staker paid not to reveal counts against quorum. The attacker takes the cheapest mix of bought
stake, switched voters, recruited non-voters and abstainers.

The take, keeping a false checkpoint past a day, is the vault: $75.9M at launch, $484M at 10x. The
table gives the staked value at which keeping one costs more than that. It takes the depth equal to
the staked value, and MONKEY halving once the theft is public:

| Owner's share of stake | Others voting | Weight that blocks | Atomistic bribes | Bribes that count the fall | At 10x, counting the fall |
|---|---|---|---|---|---|
| 0 | 10% | none, quorum fails | never | never | never |
| 0 | 30% | 30% | never | $1.52B | $9.68B |
| 25% | 10% or 30% | 32.5% or 47.5% | $30.3B | $595M | $3.80B |
| 51% | 10% or 30% | 55.9% or 65.7% | $5.02B | $292M | $1.86B |

- **The owner's majority makes the attacker buy.** Bribing every staker but the owner still leaves
  the attacker short of the owner's 51%. It must also stake the new MONKEY that tips the vote, about
  2% of the stake, which loses half its value once the theft is public.
- **What corruption then costs.** Corruption costs more than the launch vault once $292M is staked,
  if the bribed count MONKEY's fall. It costs more once $5.02B is staked, if each sells its vote for
  its own slash risk. This holds only while the owner holds more than half the stake and votes on
  every challenge, which its own watcher can do.
- **Without the owner's majority, stake alone protects little.** A staker that does not count the
  fall sells its vote for its slash risk, about 1% of its stake's value. It sells its abstention for
  nothing, since it would not be slashed for that. With no trusted stake, paying a tenth of the
  stake not to reveal breaks a 30% turnout's quorum, so no staked value suffices against such
  stakers.
- **Quorum is a liability against a false checkpoint.** A vote that misses quorum keeps the
  checkpoint, so honest turnout below the quorum keeps a false checkpoint for nothing. A lower
  quorum protects against that. With no owner, corruption costs more than the vault once $992M is
  staked at a 10% quorum, against $1.52B at 20%, for stakers who count the fall.
- **A higher quorum.** A higher quorum protects an honest checkpoint from a strike when turnout is
  low, which costs a pause, not the vault. The 20% quorum stands while the owner's share alone
  exceeds it.
- **A two-thirds majority helps the wrong side.** Keeping a false checkpoint needs more than a third
  of the revealed weight under it, half what a simple majority needs. With the owner at 51%,
  corruption then costs more than the launch vault only once $584M is staked for stakers counting
  the fall. For atomistic ones it is $29.8B, against $292M and $5.02B under a simple majority.
- **The slash deters only a losing side.** A winning attacker is never slashed. A 25% slash makes
  atomistic bribes 2.5 times dearer. With the owner at 25%, the stake needed falls from $30.3B to
  $12.1B. At 51%, where bought stake carries part of the cost, it falls from $5.02B to $3.38B.
  Against bribes that count the fall it changes little.

The commit and reveal windows stay at 12 hours each. Each extra hour lengthens every griefing hold
by an hour, and the owner's vote, the one that decides at launch, needs no more.

### A skew inside the tolerance

A signer writing its own quotes moves every source of a market together, so the divergence check
never fires. A single-source market has one quote to move. Leaving a source out of a two-source
market leaves it without a price, and a single-source market has none to leave out. The table gives
what a skew just inside each rule takes a day (`model/skew.py`):

| Rule | Crypto skew on client fills | Skimming crypto fills, launch | At 10x | The signer's own round trips from one book, launch |
|---|---|---|---|---|
| Interim, per quote | 25 bps | $43.9M | $439M | $126M (crypto) and $13.6M (index) |
| Proposed, per quote, trades within 30 s | 22.9 bps | $40.2M | $402M | $114M (crypto) and $13.6M (index) |
| Hourly size test, weighted by notional | by stratum, up to 22.9 bps | $4.49M | $44.9M | $7.40M (crypto) and $13.6M (index) |

- **A test of a signed average cannot bound a skim.** Averaging the index's distance signed against
  each client lets the signer's own fills, which sign in its favour, cancel its skim of clients in
  the same hour. Its own round trips then earn as well, so the skim reaches the per-quote room.
- **A test of the distance's size limits skim and round trips together, where it binds.** Every
  fill's distance counts at its notional, whatever its sign. The signer's skim of clients, its own
  round trips and its own fills at no profit therefore share one limit.
- **Diluting fills.** A fill at a skew up to the market's first spread earns nothing, needs no hold,
  and can be made as often as the signer likes. It therefore dilutes the hour at the spread less its
  skew.
- **Where the test binds.** There, the signer takes the most from an hour that passes the test by
  skewing its clients' fills. The best skew is 1.1 to 2.0 bps on BTC-USD, 1.4 to 2.5 on ETH-USD and
  2.0 to 2.5 on SOL-USD at launch flow, wider in more volatile strata. `skew.py` computes it
  (`under_size_test`, by market and stratum in `results/skew_size_test.csv`). Those hours give the
  signer $2.39M a day, after $24k a day of diluting fills.
- **Where it does not bind.** The test does not bind in stratum 3 on BTC-USD and ETH-USD, or in
  strata 2 and 3 on SOL-USD. There, a fill at the first spread raises the hour's mean size by less
  than the headroom. On BTC-USD in stratum 3, it rises 0.66 bps against 0.99 bps of headroom.
- **What those hours give.** The signer's break-even fills dilute those hours for nothing. It
  therefore skews clients and its own round trips by the whole per-quote room there, and in the
  untested top 1%. Those hours give $9.50M a day, from one book.
- **The spreads that would bind.** A first spread of 2.5 bps on BTC-USD and 3.6 on ETH-USD would
  bind in stratum 3. On SOL-USD, 3.7 bps would bind in stratum 2, and 5.5 in stratum 3. Stress
  level 1 charges a first-band fill 6.0 bps on BTC-USD, 8.0 on ETH-USD and 7.2 on SOL-USD, more
  than each. Whether those hours run at a wider spread is open for the owner.
- **SOL-USD's first band.** At its calibrated 2.0 bps, SOL-USD's test would bind in no stratum,
  since its calm half needs 2.1 bps. The production genesis's 2.6 bps, which the owner decided,
  binds in strata 0 and 1. It costs SOL-USD's clients about $11k a day at launch flow.
- **The other classes escape it until their histories are measured.** At the interim index,
  commodity and equity tolerances of 10 bps, skimming those classes takes $5.3M a day at launch flow
  and $53M at 10x. The signer's own round trips take what crypto's positions leave of the $61M total
  cap. That is $13.6M a day in the index markets, from one book. The commodity markets find the cap
  taken.
- **Round trips turn over as fast as the fee curve pays.** The profit fee takes 82% of a gain held
  25 seconds, and 10% of one held 15 minutes. However, 36 times as many 25-second cycles fit in the
  time. The signer therefore keeps about seven times as much an hour by closing and reopening its
  positions every 25 seconds (`best_hold`). Every round-trip figure above is at that hold.
- **One book stays under the utilisation trigger; offsetting books escape it.** The house's net
  exposure in a market, as a share of its cap, raises the market to level 1 at 80%, and to level 2
  at 95%. It does so before the next fill, and for at least the 300 s cooldown.
- **A one-sided book** therefore earns most held below 80% of its cap at level 0's spreads, which
  the figures above take.
- **Offsetting books.** The caps and the trigger use the house's net exposure, which long and short
  positions in accounts of the signer's own leave near zero. Wherever a round trip pays at all, its
  take is then limited only by the signer's margin and request rates.
- **Where a round trip pays.** A round trip pays wherever a class's tolerance exceeds its first
  spread. That is FX, index, commodity and equity. Their interim tolerances of 5, 10, 10 and 10 bps
  exceed first spreads of 0.4 to 0.5, 0.7 to 1.0, 2.0 and 2.0 to 3.0 bps.
- **Under which rules.** Those round trips pay under the interim and per-quote rules and under the
  size test. Crypto's pay under the size test in the hours where it does not bind.
- **What the one-book figures leave out.** The one-book figures above count only what the $61M total
  cap leaves room for. They therefore show none for a class that pays but finds the cap taken.
- **Where the size test binds.** There, round trips do not pay at any volume. The headroom that one
  uses costs more to buy back with diluting fills than it earns (`trips_pay` in
  `results/skew_size_test.csv`).
- **Stress level 2 stops the round trips only once the house is behind.** Neither a skim nor a round
  trip is struck, since the checkpoints are honest about the quotes they log. Neither is therefore
  limited by the window or the cap.
- **What the loss trigger sees.** The loss trigger measures the house's marked result over the
  trailing day. Every dollar skimmed from clients adds to that result what the signer's round trips
  take from it.
- **What the round trips take.** The round trips therefore take the day's skim, and the house's own
  income, $756k to $6.09M of distributions a day on the launch-cap study's range. They also take one
  15-minute slot's take before the house falls behind.
- **After that.** From then on, production's level 2 charges each fill 10 bps and four times its
  size spread. That leaves the interim rule's crypto round trips $37.9M a day, the per-quote rule's
  $23.2M and the size test's $0.19M. Skimming clients pays no spread, and goes on.

## Method

### The attacker and what it controls

The attacker holds the signer's key, from the enclave or an enclave whose memory a host corrupts. It
can sign checkpoints over any history, log quotes of its own choosing, and withdraw against its
checkpoints once the vault allows. It cannot forge client signatures, change the contracts or stop
watchers reading the chain beyond the outages modelled.

### The window and the cap

`model/window.py` draws five sources over a 5,000-year horizon, each as an alternating renewal
process. They are the outages of Arbitrum's sequencer, of each chain provider, of each watcher's
host and of the market data that a price fault is checked against, and Arbitrum's congestion:

- **The sequencer.** Arbitrum One has four recorded outages in 4.3 years, and their durations are
  drawn from them. They were on 2021-09-14 (about 45 minutes), in January 2022 (about 7 hours), in
  June 2023 (about 2 hours) and on 2023-12-15 (2 to 3 hours).
- **A chain provider,** *estimate*: four outages a year of a median 30 minutes, log-normal with a
  long tail.
- **A watcher's host,** *estimate*: a fault a month, four in five back within a median 5 minutes and
  one in five needing a person, a median 4 hours.
- **Congestion,** *estimate*: a dozen episodes a year of a median hour, in which inclusion takes a
  median 60 seconds, log-normal, against 2 seconds otherwise.
- **The market data,** *estimate*, for a price fault only: an outage a month of a median 20 minutes.
  It is either one path that every watcher shares, which blinds them together, or a path of each
  watcher's own, drawn apart.

A watcher is blind while its host is down, or every provider it uses is down. For a price fault, it
is also blind while its market data is down. Every attack posts while the sequencer is up, at one
of three times:

- at random;
- as a provider's outage starts;
- with a shared market data path, as that path's outage starts.

Every source of outages, including each watcher's host and delays, draws from a random stream of its
own. Settings that share a source therefore see the same outages of it, and the rare misses compare.

Each watcher sees the checkpoint after a poll of up to 15 seconds, and after the signed stream's or
the archive tail's lag. That lag is a median second, log-normal, and both are estimates.

A watcher that was blind first replays the log, from when it went blind to the checkpoint's seq, at
its replay rate. An availability fault waits 5 minutes more for the range to be served. The
challenge then lands after the inclusion delay.

A watcher blinded again before its challenge lands waits until it is up. Blinded during the replay,
it keeps what it has replayed. Blinded after the replay, it detects and posts again.

A challenge whose moment falls in a sequencer outage lands when the sequencer resumes, with the
attacker's withdrawal taken to win that first block. The first challenge's landing sets what the
attacker takes:

- before the window ends, the attacker takes nothing;
- after the window ends and before the checkpoint is a day old, it takes the cap;
- once the checkpoint is a day old, it takes the vault.

Each setting runs 2,000,000 attacks at random times. It also runs an attack at every provider
outage's start, 20,018 to 99,541 by how many providers the setting holds. It runs an attack at every
shared data outage's start too, 59,926.

### Bonds

`model/holds.py` takes each kind's hold for an honest checkpoint (above). It takes the withdrawals
held during it at the reference venue's median day, and the house's lost distributions at a share of
its flow.

It finds the longest hold that a budget buys by trying every count of availability and price
challenges. Each kind's bond doubles after every loss, up to a largest multiple, and replay
challenges take what is left. A price challenge ending inconclusive forfeits only its share.

That search leaves out the halving of a kind's bond after 30 days without a loss of it. A second
search (`halving_hold`) therefore runs challenges back to back. It picks each challenge as the one
that costs least an hour at the bonds that apply when it is posted, including halvings. It finds a
hold, not the longest, and the longer of the two is reported. The bond inflation attack raises a
kind's bond by losing challenges, then attacks.

### Rewards and the vote

`model/watchers.py` sets a watcher's yearly costs against the fault rate, times its chance of
winning the race (one in the number racing), times the reward.

`model/vote.py` computes the weight that an attacker needs to block or to strike, from the honest
turnout. The owner's share counts as always voting. The attacker's cost is the cheapest mix of
buying new stake and bribing.

Bribing switches participating voters, other than the owner, before it recruits stake that would not
vote. Each bribed dollar is paid its expected slash and, if it counts it, its fall. The mix is found
at the ends and stationary points of each stretch where the bribes' order is fixed, and on a grid of
the stake bought.

Keeping a checkpoint can also be bought by paying voters not to reveal until honest turnout misses
quorum.
Bisection finds the staked value at which the cheapest of these exceeds the vault.

### Price tolerances and the skew

Two measures, both of honest quotes, since the development trading server logged what the venues
sent:

- **Observers.** For every logged quote, `derive/quotes.py` reads each vantage point's newest book
  of the quote's source, stamped at or before the quote's effective time. It records the distance
  between the logged mid and that book's mid.
- **Which book counts.** A change below an unchanged top counts as the same book, freshly stamped.
  For `coinbase`, the book may come from either of Coinbase's hosts, since the engine keeps the
  later-stamped of a source's quotes.
- **An observer with no view.** An observer whose newest book is more than 5 seconds older than the
  quote had no view of it, and is counted apart.
- **The recomputed index.** `derive/quotes.py` also recomputes the engine's index at each command's
  stamp, from the observer's books and from the log's quotes as the engine stores them. The engine
  replaces a source's quote only with one stamped at or after it (`crates/core/src/marks.rs`).
- **References.** For every logged quote, `derive/references.py` reads its source's published trades
  within 1, 2, 5, 10 and 30 seconds of its effective time. It also reads the one-minute candle they
  make and, for Kraken, Kraken's own saved candle.
- **What the references record.** For each quote, it records how far the quote sits outside the
  range, zero inside it, and whether the window held no trade. It records the room that the range
  leaves a skewed quote, and the quote's signed distance from the window's mean trade.
- **The hourly fill test's inputs.** For the hourly fill test, it takes the logged index at every
  command's stamp, and its distance from the mean of both venues' trades within each window. It
  keeps the distance and its size, which the test averages. It also keeps the distance signed by the
  index's move over the 5 seconds before, the signed test that this study set aside.
- **Gaps in the trades.** It also finds the longest time that each venue went without a published
  trade of each market, in each fetched hour.

A rule's tolerance must exceed the largest honest distance it sees, or an honest quote fails a
vote. The room a skew gets is that tolerance plus the range's far edge.

Each hour has a volatility stratum. The hour's Parkinson volatility is
`ln(high / low) / sqrt(4 ln 2)`, from the high and low of the market's published Coinbase trades in
the hour. Its stratum is its rank against the rogue-operator study's year of hourly candles, in five
bands:

- stratum 0, the calm half of the year's hours;
- stratum 1, the next 30%;
- stratum 2, the next 15%;
- stratum 3, the next 4%;
- stratum 4, the top 1%.

The fill test averages the size of the index's distance over an hour's fills, each weighted by its
notional. A stratum with at least 10 recorded hours sets its own bound: its honest hours' mean plus
3.96 standard deviations of an hour's statistic. That gives one false failure a year across the
three markets.

A stratum with fewer hours takes the bound of the nearest more volatile stratum that has one. That
bound holds a calmer hour no tighter than its own would. A stratum more volatile than every stratum
with a bound has no bound, and its hours are not tested.

The standard deviation combines the spread of the honest hourly means and the sampling noise of an
hour's launch fills. An hour has 5,541 launch fills on BTC-USD, 2,486 on ETH-USD and 627 on
SOL-USD, at the rogue-operator study's fill sizes.

Fills 10 seconds apart count as independent, so an hour has 360 slots, and each slot weighs the
notional its fills carry. With fills spread at random over the slots, the hour is worth
`K / (1 + K m2 / (N m^2))` equal fills (`tolerance.py`, `effective_fills`). Here `K` is the slots,
`N` the fills, and `m` and `m2` the mean and second moment of the sizes.

`model/skew.py` prices a skew of `s` bps two ways:

- **Skimming.** The first is skimming every client fill of the class by `s`. That is an upper bound,
  since it needs each order's direction, which a signer writing its own log has.
- **Round trips.** The second is the signer's own round trips, `2s` each, less the first spread band
  on both fills and the profit fee. Each is held 25 seconds, where the fee curve leaves the most an
  hour, at an 82% fee. That gives 3,456 cycles a day for a market open around the clock.
- **The round trips' book.** The round trips use one book, held below the share of each market's cap
  at which the utilisation trigger raises its stress level. That is below 80% at level 0's spreads,
  or 95% at level 1's, whichever earns more. Across all markets, the book's positions together stay
  within the $61M total cap.
- **Stress level 2.** At stress level 2, each fill pays the level's 10 bps and four times its size
  spread, as the engine charges it.

Under the size test, `under_size_test` searches every pair of skews, on clients and on the signer's
own fills at a profit, within the per-quote room. It finds the most that an hour gives. The signer's
own round trips at a profit are at most the notional that positions at the cap turn over in an hour.
A day is 24 hours, each stratum at its share of the year's hours and at its own bound. An untested
stratum's hours give the whole per-quote room.

The signer's own fills at a skew up to the spread earn nothing, need no hold, and dilute the hour
without limit, at the skew that buys headroom cheapest (`dilution_cost`). The honest distance is
taken as normal, with its measured mean and standard deviation. A skew's rise in the mean size is
computed against it.

## Data and sources

- **The venues, from two vantage points.** `fetch/record_venues.py` records Coinbase's and Kraken's
  books, trades and clocks for BTC-USD, ETH-USD and SOL-USD. It uses the channels that the trading
  server reads: Coinbase Advanced Trade's `level2`, Coinbase Exchange's `level2_batch` and Kraken's
  v2 `book` at depth 10.
- **What the recorder writes.** It writes the top of book each time it changes, and the stamp of an
  update that leaves the top standing at most once a second. Both are stamped with the venue's time
  and the recording machine's clock. It also writes every trade, and the venue's clock from
  heartbeats and pings.
- **The recorder's checks.** It checks Kraken's checksum and Coinbase's sequence numbers as the
  trading server's adapters do, and reconnects when either fails. It closes each hour's file whole
  when stopped.
- **Where and when it ran.** It ran from 17:09 UTC on 2026-12-14 at two vantage points, one in the
  United Kingdom and one in Poland. The Polish one is an OVH server whose clock NTP holds within a
  millisecond. The recorder in Poland stopped at 17:10 UTC on 2026-12-23, and the one in the United
  Kingdom at 18:16 UTC. Lines that leave the top standing are recorded from 18:29 UTC on 2026-12-14.
- **Restarts.** Both recorders were restarted at 21:15 UTC on 2026-12-14 to take a fix to how they
  resync a book, each down about a minute.
- **The move on 2026-12-15.** At 07:57 UTC, the recorder in the United Kingdom and the trading
  server moved, with the data recorded so far, to a directory outside every checkout of the
  repository. Removing a checkout therefore cannot take them, and the two restarted from there. The
  recorder stopped at 07:57:27, and started again at 07:57:29.
- **The trading server's log.** A development trading server, built from `main` at commit
  [e76e932c7](https://github.com/monkey-trading/engine/commit/e76e932c7), prices the same markets
  from the live venues, connected as production connects (`fetch/node_config.py`). It logs each
  quote it takes as a `Prices` command.
- **Keeping the quotes.** The trading server ran beside the recording. Each finished segment's
  quotes were kept and the segment removed, so the recording fits the recording machine.
- **Fresh logs.** The trading server started on a fresh log four times. The move at 07:57 UTC on
  2026-12-15 was the first. The recording machine's disk filled at 11:13 UTC on 2026-12-18 and at
  10:45 UTC on 2026-12-21, and the trading server stopped each time. A supervisor restarted it. On
  2026-12-21 it stopped once more, four seconds after its restart, while the disk was still full.
- **The gaps in the log.** Between the old log's last price and the new log's first, the gaps were
  2.4 seconds on 2026-12-15, 21.0 seconds on 2026-12-18, and 5.0 and 56.8 seconds on 2026-12-21.
  Every segment of each old log that the extractor had not yet reached was kept as its quotes once
  the recording ended.
- **The venues' published trades.** `fetch/history.py` pulls every Coinbase Exchange and Kraken
  trade of each recorded hour through the rogue-operator study's checked pulls. Coinbase Advanced
  Trade and Exchange report the same trades. The first 17 hours were pulled an hour at a time as
  the recording went, and the rest once it had ended. `fetch/kraken_ohlc.py` saves Kraken's
  one-minute candles every six hours.
- **The chain.** `chain/measure.py`, `chain/src/RangeProbe.sol` and `chain/checkpoint.py` ran from a
  staging key on Arbitrum Sepolia. `data/derived/chain_measure.json` and `chain_checkpoint.json`
  hold every transaction. Arbitrum One was read through ArbGasInfo and NodeInterface, read-only.
- **The ML-DSA-65 check's gas** is the hybrid vault's recorded snapshot of a first post, 1,811,340
  gas in the call. It is `postCheckpointHybridCold` in `contracts/snapshots/Vault.json` at commit
  [3cbaf216e](https://github.com/monkey-trading/engine/commit/3cbaf216e), kept in
  `data/derived/mldsa_snapshot.json`.
- **The ECDSA baseline.** Against it stands an ECDSA first post's call. That is 137,726 gas for a
  post with a parent in `contracts/test/Checkpoints.t.sol`'s trace, plus the 33,613 that a first
  post measured more on Arbitrum Sepolia.
- **The replay at launch scale.** `sequencer::recovery_scale::bench::replay_bench` ran on this
  release at 100,000 accounts (`data/derived/replay_bench.json`). It replayed an hour of launch flow
  (623,978 commands) and an hour of ten times it (923,569), each twice. It replayed the launch hour
  once more, checking every seal on four threads.
- **Flow, house and vault.** The cap calibration's flow (`research/cap-calibration/data/derived/`),
  its reference venue's daily withdrawals and USDC, the launch-cap study's distributions, and the
  production genesis's caps, spreads, stress levels and price rules
  (`config/production-genesis.toml`).

## Limits

- **Two vantage points, both in Europe.** Both see the venues' books at the venues' own
  timestamps, so the distances they measure are near identical. No vantage point in the United
  States or Asia recorded, since the study held no key to create one.
- **Only crypto is measured.** An FX, index, commodity or equity tolerance needs two records. One is
  the vendor's history of the market, which a voter reads. The other is the trading server's own
  log of the quotes it took from that vendor, which the history is measured against.
- **What the vendors' plans hold.** The study's vendor data plans hold the histories. Massive's
  plan holds forex quotes, and futures quotes and trades for the index and commodity markets.
  Alpaca's holds consolidated quotes and trades for the US shares. Massive's stock quotes and trades
  are not on its plan.
- **What is missing.** The recording's trading server priced crypto only, so no log holds its quotes
  of the other classes. Logging them takes a vendor connection apart from the trading server's own,
  since each vendor allows one live connection per account.
- **What stands meanwhile.** The interim tolerances stand for those classes, and the hourly test
  does not cover them. Their skims and round trips above are at the interim values.
- **Outage and congestion rates are estimates** but for the sequencer's, and so are the stream's lag
  and a challenge's inclusion time; no watcher has run yet to measure them. Real watchers may share
  hosting, software and providers in ways the model does not see; the shared-provider rows show what
  that costs.
- **The window model leaves out** a sequencer that censors watchers, an attacker that can cause a
  sequencer outage or congestion, and watchers' software faults. It counts a challenge that lands as
  one that strikes, which a price challenge of a quote logged while its venue is down does not.
- **The window model's watchers fail only at random.** An operator corrupting its own enclave knows
  the watchers it pays for and could flood their hosts and providers as it posts, blinding both past
  the window. The 3 in 2,000,000 holds only while the operator can neither reach nor name them. They
  must be watchers that it funds through a grant but does not host. Parties that it does not pick
  must run them, on hosts and providers that it is not told of.
- **The hold costs rest on a guessed flow loss.** Nothing measures how much of its flow the house
  loses while withdrawals are held; the tables span a tenth to half.
- **The vote model is static.** Turnout, the owner's share, MONKEY's depth and its fall after a
  theft are inputs, not data, and a bribe market may price votes otherwise than a voter's own
  expected loss.
- **The fill test's bound stands in commands' stamps for fills.** Live fills cluster where clients
  trade, which may sit at larger or smaller distances, and their flow may cluster in time more than
  at random, counting for fewer fills. The bound needs the live fills' own honest history once they
  exist.
- **The size test's extraction takes the honest distance as normal,** with its measured standard
  deviation. The measured distance is more peaked, under which a skew raises the mean size sooner.
- **However, the signer can aim its skew.** The signer sees the trades printed in the first half of
  each fill's reference window. It can skew most where the distance already points against the
  client, which raises the mean size less than an independent skew does. The figure may therefore
  lean low.
- **Diluting fills.** The extraction takes the signer's diluting fills as unlimited. The request
  rate and the limit on working orders at an account's volume tier restrict that account's fills.
  However, the signer can open many accounts.
- **Fills 10 seconds apart are taken as independent.** Each fill's reference averages the trades
  within 5 seconds either side. Fills exactly 10 seconds apart share none of them, but fills at
  random in neighbouring slots share about a sixth. That, and a correlation of the index's distance
  that outlasts 10 seconds, leave an hour fewer independent fills than counted. That gives a
  noisier statistic, and more honest failures. The study does not measure it.
- **Each bound rests on few hours.** A stratum's spread of hourly means comes from 14 to 89 hours of
  nine days, and neighbouring hours are not independent. If a stratum's spread is 25% wider than
  measured, its honest hours fail 3.4 to 15.4 times as often as the bound intends (`report.md`).
- **Client flow is spread evenly over the strata.** Each stratum's hours carry the same client
  flow. Trading volume usually rises with volatility, and the test binds least in volatile hours,
  so the take under the test may lean low.
- **An hour's stratum comes from the venue's published trades.** A signer that moves Coinbase's
  trades enough to raise an hour's volatility loosens that hour's bound. Raising it into the top 1%
  leaves the hour untested.
- **A fill with no trade in its window is untested.** A fill whose 5-second window holds no trade
  of either venue is left out of its hour's statistic. A signer that skews only such fills escapes
  the test, on at most 0.03% of the recorded timestamps.
- **Only crypto's watchers have a data path of their own.** The other classes' watchers would take
  the trading server's vendors, Massive and Alpaca. An outage of one is therefore the shared-path
  case for those classes. The price rows of the window's table hold for them only once each watcher
  has a source apart from those vendors. A vendor's outage that also stops the trading server's feed
  is a venue's own outage, in which a vote on a quote stays inconclusive.
- **The skew's skimming figure is a bound,** and its round trips leave out the toxicity score's
  add-on and the exposure clients' own positions take of the caps.
- **The reference venue's withdrawals** come from ten days after its launch, at higher churn than a
  mature book.
- **A v3 checkpoint's cost is built from parts:** the measured ECDSA post, the hybrid check's
  recorded gas and the measured slot cost; no v3 vault exists to post to yet.

## Re-running

From a virtualenv outside the repository (Python 3.12 or newer), in this directory:

```sh
python3 -m venv ~/.venvs/watcher-calibration && ~/.venvs/watcher-calibration/bin/pip install -r requirements.txt
~/.venvs/watcher-calibration/bin/python -I -m pytest tests   # the models on hand-worked cases
~/.venvs/watcher-calibration/bin/python -I run.py all        # every stage, then results/
```

`run.py all` reads only the committed `data/derived/` and the other studies' committed data, and
needs no network. It takes about fourteen minutes, most of it the window's Monte Carlo. A second run
writes the same files. `results/proposal.toml` is kept by hand, and the tests hold its values to the
stages'.

To rebuild the data:

```sh
# At each vantage point, for a week or more, and the trading server beside one of them:
nice python -I fetch/record_venues.py data/raw/<vantage point> 777600
while :; do python -I fetch/kraken_ohlc.py data/raw/<vantage point>/ohlc; sleep 21600; done
python -I fetch/node_config.py ../../config/dev.toml data/raw/node/config.toml data/raw/node/data
engine run --config data/raw/node/config.toml
python -I fetch/extract_segments.py data/raw/node/data/log data/raw/node/quotes   # keeps finished segments as quotes
# When the node stops and restarts on a fresh log, stop the loop above and take the old log's newest segments, which it
# keeps back for the node, from the stopped log into the same quotes directory (this removes none); derive/quotes.py
# then reads the new log with every earlier log's quotes beside it:
python -I fetch/extract_segments.py --stopped <old log directory> data/raw/node/quotes
# Each closed hour, or once the recording ends:
python -I fetch/history.py data/raw <first hour YYYYmmddHH> <last hour YYYYmmddHH>
# Once it ends (--until leaves out the commands from that hour on, the hour after the recording's last):
python -I derive/quotes.py data/raw/node/data/log data/derived --until <YYYYmmddHH> \
  local=data/raw/local ovh=data/raw/ovh
python -I derive/references.py data/raw/node/data/log data/raw data/derived --until <YYYYmmddHH>
# The probe's commands, as the engine's command identity hashes them (a CommandEntry without the log line's envelope),
# from consecutive commands of a segment; then the chain, from a funded Arbitrum Sepolia key, with staging's mock USDC
# and timelock for the vault:
python -I fetch/log_sample.py <segment> <first seq> 600 data/derived/log_entries.jsonl.gz
python -I chain/measure.py data/raw/chain/measure.json <mnemonic file> <index>
python -I chain/checkpoint.py data/derived/chain_checkpoint.json <mnemonic file> <index> <usdc> <timelock>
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

Raw data goes to `data/raw/`, which is gitignored. A recording meant to outlive the checkout, as
this one does, goes to a directory outside it instead, with the same layout under another root. The
models are in [`model/`](model), their tests in [`tests/`](tests), and every result in
[`results/`](results).

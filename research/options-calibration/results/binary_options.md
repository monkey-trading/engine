<!-- prose-check -->
# Binary options

A binary is a yes/no bet on where the trading server's BTC-USD or ETH-USD price settles. Each bet
has a strike, which is a fixed price. A yes pays one USDC if the settled price is at or above the
strike at expiry, and nothing otherwise. A bet is bought at a price between 0 and 1, which reads as
a probability. It can be sold back at the bid, which is the current buying price less the spread.

- [Terms](#terms)
- [The quote](#the-quote):
  - [Short-dated volatility](#short-dated-volatility)
  - [Jumps](#jumps)
  - [Bounds on the quote](#bounds-on-the-quote)
- [The settlement window](#the-settlement-window)
- [The strike ladder](#the-strike-ladder)
- [Spread, cut-off and payout caps](#spread-cut-off-and-payout-caps):
  - [The offset grids](#the-offset-grids)
  - [Hourly expiries](#hourly-expiries)
- [The binary proposal](#the-binary-proposal)

The study sizes the bets for BTC-USD and ETH-USD at daily and weekly expiries. It analyses hourly
expiries and defers them. The house is the trading server's own account, which takes the other side
of every bet. It lists a fixed ladder of round strikes for each expiry. Each expiry's set of strikes
is offset from the others. A bet settles only at its expiry, on the trading server's price.

A bet is paid for in full up front. A yes costs its price, and a no costs one USDC minus that price.
The house's risk is therefore the net payout of the bets that it holds. The production configuration
holds the values in [the binary proposal](#the-binary-proposal) as its launch values, which the
owner has yet to confirm.

## Terms

The page uses these terms:

- **A basis point (bps)** is a hundredth of a percent.
- **The index** is a market's price on the trading server. For BTC-USD and ETH-USD, it is the mean
  of Coinbase's and Kraken's prices. The study measures the index's history on single-venue candles,
  not on that two-venue mean. [The README's data and sources](../README.md#data-and-sources) name
  them.
- **The volatility index** is Deribit's 30-day volatility index, DVOL. Deribit is the options venue
  whose public data the study reads. Volatility is given in points, as an annualised percentage.
- **Implied volatility (IV)** is the volatility at which an option's price fits the Black-Scholes
  model. An option at the money (ATM) has its strike at the forward. The forward is the price agreed
  now for delivery at expiry. The study takes the venue's index price at each trade as its forward.
- **The options** are the European calls and puts that [the study's README](../README.md) sizes.
  They have a settlement average and a loss budget of their own, apart from the binaries'.
- **Moneyness** is a strike's distance from the forward, as the logarithm of their ratio, in
  standard deviations of the move to expiry.
- **The smile** is how IV varies with the strike. Its skew is its tilt, in volatility points per
  standard deviation of moneyness. Its curvature is its bend, in points per squared standard
  deviation.
- **A normal** is the normal distribution. "A normal's share" is the share of moves that a normal
  distribution would give.
- **A series** is one expiry's set of bets, or, at the venue, one expiry's options.
- **A strike market** is one strike of one expiry, which the trading server lists as a market of its
  own.
- **A ladder** is the set of strikes listed for one expiry, and **a rung** is one strike of it. As a
  distance, a rung is the spacing between two adjacent strikes, which is the strike step.
- **A bet's outcome**, or its answer, is whether it pays.
- **The last print** is the index's last value before expiry.
- **The mid** is the price halfway between the bid and the ask. **A mark** is the price at which an
  open bet is valued, which is its mid. **Notional** is a size in dollars.
- **The core volatility** is the volatility index times a ratio, set so that the median move of the
  index is the size that a normal distribution gives. **A core deviation** is the core volatility
  scaled to a move's horizon.
- **A nat** is the unit of a log likelihood in natural logarithms.

## The quote

### Short-dated volatility

Deribit lists a daily series that expires at 08:00 UTC, and no shorter series. The shortest IV that
the public data holds is therefore the daily series' own, in its last hours.

The study takes the series' ATM level for each expiry and each bucket of hours to expiry. The level
is the median IV of the trades within one standard deviation of the forward. Each trade is weighted
by the square root of its size, after the size is capped at 5 contracts. The level is a
median and not a fit, because the last hours hold only two or three strikes.

The levels come from the 884,000 BTC and 574,000 ETH trades on a daily series since 2023
(`results/short_levels.csv`). The level is lower than the volatility index in the quiet hours before
08:00, and close to it across a day:

| Hours to expiry | BTC estimates | BTC ATM, median | BTC over the volatility index | ETH estimates | ETH ATM, median | ETH over the volatility index |
|---|---|---|---|---|---|---|
| 0.5 to 1 | 219 | 42.8 | 0.80 | 189 | 58.4 | 0.86 |
| 1 to 2 | 620 | 39.6 | 0.77 | 534 | 53.7 | 0.80 |
| 2 to 4 | 1,039 | 36.3 | 0.73 | 919 | 50.0 | 0.77 |
| 4 to 6 | 1,209 | 35.7 | 0.74 | 1,089 | 49.1 | 0.77 |
| 18 to 24 | 1,402 | 41.8 | 0.89 | 1,389 | 53.6 | 0.89 |

In the series' last hours, the smile is more curved than the weekly series' smile. Pooled over days,
BTC's skew is -1.3 and its curvature 4.0 in the last two hours, and ETH's are -2.2 and 5.1. BTC's
weekly series has a skew of -1.9 and a curvature of 2.8.

The level is noisy. Between estimates an hour apart, BTC's level moves 3.1 points at the median and
25 points at the 99th percentile. ETH's moves 3.7 points at the median and 31 points at the 99th
percentile. Over the same hour, the volatility index moves 2.6 points at the 99th percentile. A
bound set on the series' level would therefore be loose.

A gap is the time between consecutive near-the-money trades of one expiry in its last six hours,
across the edges of the hour buckets. Some gaps span a bucket that has trades but no level estimate.
Such a bucket cannot say which of its trades were near the money, so its gaps are left out. There
are 95 such gaps for BTC and 59 for ETH.

Trades near the money on the series are more than 5 minutes apart in 9% of gaps for BTC, and in 11%
for ETH. They are more than 30 minutes apart in 0.5% of gaps for BTC, and 0.8% for ETH
(`results/short_gaps.csv`).

The house should not quote a binary from the daily series' ATM level. A binary's price is the
probability that the move exceeds a strike. The index's moves have a narrower core than their
variance suggests.

To measure the core, divide each move of the index by the core deviation at its horizon. The ratio
behind that deviation is set so that the median size of these scaled moves is a standard normal's,
0.6745. A move beyond one core deviation is then more frequent than a normal's, and a move beyond
two is many times more frequent:

| | Core over the volatility index | Series level over the volatility index | Core over the series level | Beyond 1, normal | Beyond 1, history | Beyond 2, normal | Beyond 2, history |
|---|---|---|---|---|---|---|---|
| BTC hourly | 0.584 | 0.749 | 0.63 | 0.159 | 0.171 | 0.023 | 0.059 |
| BTC daily | 0.663 | 0.887 | 0.75 | 0.159 | 0.176 | 0.023 | 0.059 |
| BTC weekly | 0.725 | 0.915 | 0.79 | 0.159 | 0.171 | 0.023 | 0.055 |
| ETH hourly | 0.623 | 0.792 | 0.62 | 0.159 | 0.173 | 0.023 | 0.060 |
| ETH daily | 0.726 | 0.892 | 0.81 | 0.159 | 0.177 | 0.023 | 0.056 |
| ETH weekly | 0.801 | 0.931 | 0.86 | 0.159 | 0.171 | 0.023 | 0.051 |

For bets with an hour to expiry, the ratio of the core volatility to the volatility index is the
root mean square of 24 ratios. There is one ratio for each UTC hour of the day. In the hourly rows,
the column of the core over the series level compares the two in the series' own hours, 02:00 to
07:00 UTC. In those hours the core is 0.48 of the volatility index for BTC and 0.51 for ETH.

A normal distribution with the series' level as its volatility is 16% to 62% wider than the core. It
prices a strike one core deviation above the index at 0.26 for BTC's hourly bet, where history gives
0.171.

The proposal quotes the core, and quotes it for the life that a bet has left. Each ratio belongs to
a horizon, because the tails thin as moves are summed, and the ratio grows with the horizon. A bet
with an hour to expiry takes the hourly ratio. A bet with a day to expiry takes the daily ratio, and
a bet with a week takes the weekly ratio. Between them, the ratio follows straight lines in the
logarithm of the time to expiry, so that a quote never steps as the time runs out.

Each UTC hour has a factor, which is that hour's core volatility relative to the day's. The ratio of
the core to the volatility index by hour runs from 0.45 to 0.85 for BTC, and from 0.47 to 0.92 for
ETH (`results/hour_profile.csv`). The hours that a bet has left set a factor on its ratio. That
factor is the root mean square of the hour factors over those hours, divided by their root mean
square over a whole day.

An hourly bet is quoted at its own hour's factor. For BTC, that factor runs from 0.76 at 04:00 UTC
to 1.46 at 14:00, and for ETH from 0.75 to 1.47. 04:00 UTC is Asian midday and the European and
American night. 14:00 UTC is the US open. A daily or weekly bet always ends in the hour from 07:00
to 08:00, whose factor is 0.84 for BTC and 0.85 for ETH.

The series' level carries more information about the next hours than the volatility index does. The
study takes the 3,254 BTC and ETH estimates whose expiry's 08:00 settlement is known. Each estimate
forecasts the move to that settlement, from what was known at the last trade of its bucket.

The series' level gives a log likelihood 0.14 to 0.81 nats higher per estimate than the volatility
index does (`results/quote_base.csv`). The difference is two standard errors or more in 6 of the 8
buckets.

The series' level exists only for the last six hours before 08:00. The proposal therefore keeps the
volatility index as the quote's one input that is always present. It leaves the series' level as a
refinement that the trading server's binary options may add. A quote on the series' level would need
a tail table of its own.

The smile's slope moves a binary's price by a few cents, and history sides with the flat smile. A
binary's price is the negative of the slope of the call's price against its strike. On the pooled
smile, scaled to the core, a yes half a deviation below the index is worth 4 cents more than on a
flat smile. A yes half a deviation above the index is worth 2 cents less.

For BTC's hourly bets, history's shares match the flat smile's prices (`results/smile_slope.csv`).
Half a deviation below the index, the yes is worth 0.691 on a flat smile and 0.732 on the pooled
smile, and history gives 0.701. Half a deviation above the index, the yes is worth 0.309 on a flat
smile and 0.286 on the pooled smile, and history gives 0.308. The proposal prices on a flat
smile. The smile's wings are its far strikes. The tail floors carry what the wings would add.

### Jumps

The tails are not a normal's. Beyond three core deviations, a normal has 0.13% of moves on a side,
and history has 2.0% to 2.6% on BTC at every horizon. Beyond four, history has 0.8% to 1.3%, where a
normal has none.

Scale the history and a normal distribution to the same median move. The history's 99th percentile
move is then 1.6 to 2.1 times the normal's, and its 99.9th percentile move 1.7 to 3.2 times. In the
table, `k` is a distance from the index in core deviations. The shares differ little
between horizons, markets and sides (`results/jump_tails.csv`):

| Beyond k, BTC | 1 | 1.5 | 2 | 2.5 | 3 | 3.5 | 4 |
|---|---|---|---|---|---|---|---|
| A normal, one side | 0.159 | 0.067 | 0.023 | 0.0062 | 0.0013 | 0.00023 | 0.00003 |
| Hourly, up / down | 0.174 / 0.169 | 0.099 / 0.098 | 0.059 / 0.060 | 0.037 / 0.039 | 0.024 / 0.026 | 0.017 / 0.018 | 0.011 / 0.013 |
| Daily, up / down | 0.177 / 0.176 | 0.102 / 0.101 | 0.059 / 0.059 | 0.036 / 0.033 | 0.021 / 0.020 | 0.012 / 0.013 | 0.008 / 0.009 |
| Weekly, up / down | 0.177 / 0.166 | 0.099 / 0.090 | 0.060 / 0.051 | 0.037 / 0.032 | 0.021 / 0.022 | 0.014 / 0.014 | 0.009 / 0.009 |

The shares move with the year (`results/jump_tails_by_year.csv`). The share of BTC's hourly moves
beyond two deviations was 4.2% to 4.7% in 2023, and 7.2% to 7.5% in 2026. Beyond one deviation, it
was 13% to 14% in 2023 and 19% to 20% in 2026. The table gives the five-year averages, and these
shares are parameters to estimate again on live fills.

A normal prices a strike three deviations out at 0.13 cents. A client would buy a yes at that price
for a 2% chance. The proposal therefore floors every price at the share of history that moved that
far, side by side and horizon by horizon:

- The yes price of a strike above the index is at least the up share at its distance.
- The yes price of a strike below the index is at most one minus the down share at its distance.

A floor starts at one deviation. Inside one deviation, it holds at its value at one deviation, so
that a price never rises with the strike. A bet's floors are those of the three horizons' tables,
weighted by the logarithm of its time to expiry, as its ratio is. The proposal stores the three
horizons' tables as `tail_floors`.

Inside about 0.93 deviations, the price is the normal distribution's, at the core volatility. It is
within 2.1 cents of history on either side there. The base spread, described below, covers the part
of that difference that is the same on both sides. The one-sided part that the sample's drift adds,
up to 1.3 cents on a side, is not priced.

The hourly tails rest on 48,263 windows, the daily on 2,010 independent days and the weekly on 286
weeks. The weekly floors at three deviations therefore rest on 6 events.

### Bounds on the quote

The quoted level is the volatility index times a ratio. The bounds are on the quoted level, as the
options' bounds are on their smile's ATM level. The bounds are these:

- a floor and a ceiling on the quoted level, set from its history across every ratio at which a bet
  can be quoted;
- a step a minute and a step an hour, each the largest change of the quoted level allowed over that
  interval;
- a staleness limit on the age of the quoted level. Past it, a quote on the stored level may differ
  by more than a cent from a quote on the level that the volatility index now gives.

The smallest ratio is an hourly bet's ratio at the quietest hour's factor, and the largest is its
ratio at the busiest hour's factor. The lowest and highest quoted levels come from those two ratios.
A daily or weekly bet's ratio lies between the smallest and the largest ratio. The busiest hour is
from 14:00 to 15:00 UTC, where the largest ratio is 0.85 for BTC and 0.92 for ETH.

At a strike one deviation out, a bet's price changes by at most 0.242 times the relative change of
the quoted level. A one-cent change in the price therefore takes a 4.1% change in the level.
`results/binary_hits.csv` counts how often history broke each bound:

| Bound | BTC | ETH | History against it |
|---|---|---|---|
| Level floor | 10 points | 10 points | no hits in 297,018 quoted levels each |
| Level ceiling | 175 points | 225 points | no hits |
| Step per minute | 0.75 points | 0.75 points | 4 of 267,312 minutes (BTC), 17 of 267,316 (ETH) |
| Step per hour | 6.5 points | 7.5 points | 48 of 49,501 hours (BTC), 41 of 49,501 (ETH) |
| Staleness | 10 minutes | 15 minutes | 208 of 267,157 windows (BTC), 147 of 267,090 (ETH) |

The floor is the lowest quoted level, rounded down to a multiple of 5. The ceiling is 1.1 times the
highest, rounded up to a multiple of 25. Both follow the options' rule for their bounds. The step a
minute is the volatility index's 99.99th percentile change in a minute, times the largest ratio,
rounded up to a quarter of a point. The step an hour is its 99.9th percentile change in an hour,
times the largest ratio, rounded up to half a point.

The staleness limit is the longest age tried at which the 99.9th percentile of the level's drift
keeps a quote within a cent of a quote on the current level. A real spike moves the level past a
step, and the quote then follows it a step at a time.

## The settlement window

The options settle on a 30-minute average, which for an hourly bet would be half of its life. An
average over the last `w` of a life `T` has the variance of a move over `T - 2w/3`. `T` is the
bet's life and `w` the window's length, in the same unit of time. A bet settled on the average can
have a different outcome from one settled on the last print.

The study takes 17,135 hourly expiries of BTC, with strikes spread across plus and minus one
deviation of the move over half the bet's life. A 5-minute average changes the answer of 3.1% of
bets, a 10-minute average 4.8% and a 30-minute average 9.5%. At 30 minutes, the answer of 1.9% of
daily bets changes, and 0.8% of weekly bets (`results/window_flip.csv`).

At 30 minutes, an hourly bet's average lags the last print by 0.07% of the index at the median and
0.67% at the 99th percentile. At 5 minutes, it lags by 0.21% at the 99th percentile
(`results/window_gap.csv`).

A longer window buys protection from a bad quote, and from a push. A bad quote is a wrong price from
one venue that feeds the index. A push is a trader moving the venues' prices to move the
settlement.

The index is the mean of two venues, and the trading server gives no price when they differ by more
than 25 bps. One source can therefore be wrong by at most 25 bps. If it is wrong by that much for a
minute, it moves the index by 12.5 bps for that minute. It moves the average by 12.5 bps divided by
the window's minutes. Against an hourly rung, a one-minute window lets that move cross 1.05 of a
rung, and a five-minute window holds it to 0.21.

The protection is set on the tightest rung that the ladder lists at any quoted level from the 10th
percentile up, after the strike step is rounded. That is 12.0 bps for an hourly BTC bet, where the
median level's rung would also be 12.0 bps. The derivation price is the last price in the study's
minute data, $83,678 for BTC and $2,534 for ETH. In nine hours of ten, the ladder is no tighter at
the derivation price.

A strike step rounds to the nearest of 1, 2, 2.5 and 5 times a power of ten, by the distance
between their logarithms. A weekly step must be a multiple of the daily step, so it can fall as the
daily step grows. At a BTC price of $35,000, two quoted levels list these steps:

| Quoted level | Daily strike step | Weekly strike step |
|---|---|---|
| The 10th percentile level | $200 | $600 |
| A level 3% above it | $250 | $500 |

The weekly figures are therefore taken at the smallest weekly step over the levels. Each weekly
ceiling is net of the daily ceilings of the daily strikes that its push reaches. The study counts
those strikes at the daily step paired with that smallest weekly step, taking the pair whose push
reaches the most. At the derivation price, no level lists a weekly step below the 10th percentile
level's.

The rounded step changes with the price. A rung that is tighter in basis points lets a bad quote
move the average further, and makes a push cheaper. The window therefore holds only while the index
stays in a band. Each expiry has its own band, set by the same rule, which
`results/binary_rules.json` holds as `spot_band_low_usd` and `spot_band_high_usd`:

| Band, USD | Hourly | Daily | Weekly |
|---|---|---|---|
| BTC | $72,049 to $99,638 | $56,428 to $112,308 | $78,035 to $122,857 |
| ETH | $2,328 to $4,634 | $2,305 to $3,629 | $2,497 to $4,969 |

A band holds the index prices at which both of these conditions hold:

- the smallest rounded strike step, across the quoted levels tested from the 10th percentile up,
  stays the same;
- a bad quote moves the average by at most a quarter of a rung.

The band ends where either condition fails.

The payout ceilings are priced at the tightest rung that the band allows, at the band's top. The
window's protection and the ceilings are therefore valid across the band, and the ceilings are lower
than a push costs anywhere else in it.

An expiry's window and ceilings are derived again when the price leaves that expiry's band. To
derive them again, run the ladder stage with the new prices, and then the rules and proposal stages,
from `research/options-calibration/`:

```shell
python -I run.py ladder --spot BTC=<price> --spot ETH=<price>
python -I run.py binrules && python -I run.py binproposal
```

Each `<price>` is that market's current index price in USD. Among other files, the stages write
`results/ladder.csv`, `results/binary_rules.json` and `results/binary_proposal.toml`.
[The README's re-running section](../README.md#re-running) gives the stages' prerequisites. The
quote, the tails and the house's caps do not depend on the price.

**A new derivation takes effect only from the next weekly expiry's listing. Until then, the week's
daily expiries keep the daily strike step that was fixed when the weekly expiry was listed. That
step's window and ceilings hold only while the index stays inside its band.**

A push's cost is the cost of sweeping the books to the depth that moves the index. The study
measured it on the public order books of both venues, in 8 snapshots of each market's two books. The
snapshots were taken from 15:34 to 17:20 UTC on 2 December 2026 (`results/book_depth.csv`). The
study uses the thinnest snapshot:

| Depth | BTC Coinbase, notional | BTC Coinbase, sweep cost | BTC Kraken, notional | BTC Kraken, sweep cost |
|---|---|---|---|---|
| 5 bps | $0.2M | $161 | $0.1M | $100 |
| 10 bps | $1.0M | $1,253 | $2.0M | $2,870 |
| 20 bps | $1.9M | $3,906 | $4.1M | $7,496 |
| 50 bps | $4.0M | $17,507 | $7.2M | $28,269 |

A sweep's cost is its slippage against the mid on the way in, and again on the way out. To flip the
strike beside the settlement, a push must move the settlement by some part of a rung. The study
takes a quarter of a rung, 2.5 bps of the index for an hourly BTC bet.

The push moves both venues by that amount, or one venue by twice that amount. It can move one venue
only while the trading server's 25 bps limit lets the venues differ by that much. The cheapest push
costs $2. Holding the book there through the window costs at least that once for each minute, since
the books refill at least that often.

The most that a strike may pay is that cost times the window's minutes, rounded down to two
significant figures. That is $11 for an hourly BTC bet, which is why hourly bets are deferred. For a
daily bet, it is the proposal's `max_strike_payout_usdc`. A weekly bet's ceiling is net of the daily
strikes that its push reaches.

**That ceiling is the cost of that push, and not a limit on every attack.** An attacker who sees the
average near a strike needs less, and the ceiling falls steeply with the push's reach (USDC):

| Reach of a push, of a rung | 1/16 | 1/8 | 1/4 | 1/2 |
|---|---|---|---|---|
| BTC hourly | $0 | $0 | $11 | $1,700 |
| ETH hourly | $0 | $10 | $110 | $1,500 |
| BTC daily | $780 | $11,000 | $130,000 | $380,000 |
| ETH daily | $6,000 | $32,000 | $130,000 | $400,000 |
| BTC weekly | $110,000 | $340,000 | $1,000,000 | $2,400,000 |
| ETH weekly | $76,000 | $250,000 | $670,000 | $2,200,000 |

For BTC's hourly bets, a longer window multiplies the ceiling, and divides the bad quote's move. It
also keeps less of the move's variance, and changes more outcomes against the last print:

| Window | Answers changed | Bad quote, in rungs | Variance kept | Strike ceiling |
|---|---|---|---|---|
| 1 minute | 0.0% | 1.05 | 99% | $2 |
| 2 minutes | 1.4% | 0.52 | 98% | $4 |
| 5 minutes | 3.1% | 0.21 | 94% | $11 |
| 10 minutes | 4.8% | 0.10 | 89% | $22 |
| 15 minutes | 6.4% | 0.07 | 83% | $34 |
| 30 minutes | 9.5% | 0.03 | 67% | $68 |

Daily and weekly bets settle on the options' 30-minute average. An hourly bet would take the
shortest window under which a bad quote moves the average by at most a quarter of a rung. That is 5
minutes, in both markets.

For BTC at 30 minutes, the answers change for 1.9% of daily bets and 0.8% of weekly bets, as the
options' answers do. The daily and weekly bets' rungs are wide enough that the same bad quote moves
the average 0.007 of a rung. The average of an hourly bet would start 5 minutes before expiry. At
the cut-off, that average has not begun, so the quote still prices the whole window.

## The strike ladder

A deviation here is the standard deviation of the index's move over the bet's life, at the quoted
level. `alpha` is the rung's width in deviations, and `H` is how many deviations the ladder reaches
either side of the index. The strikes are round numbers. The strike step is whichever of 1, 2, 2.5
and 5 times a power of ten is nearest `alpha` times a deviation at listing, in dollars.

At `alpha` 0.5, adjacent yes prices at the money differ by 15 to 22 cents at the median level, which
a trader reads as a change of odds. At 0.25 they differ by 8 to 13 cents, and the ladder holds twice
the markets. At 0.75 they differ by 21 to 37 cents (`results/ladder.csv`).

The ladder covers 2.5 deviations either side. In history, at most 4% to 7.2% of settlements fall
outside a ladder that long. That figure is an upper bound, because it takes the tails above at the
ladder's nearer end on both sides. A yes price at an end rung is floored at history's share of moves
beyond 2.5 deviations, which is 3% to 4%. The rounded ladders reach beyond 2.5 deviations, to end
rungs whose floor is 1.4% to 2.8% at the median level.

| BTC at the derivation price, $83,678 | Hourly | Daily | Weekly |
|---|---|---|---|
| A deviation of the quote at the median level | 26.5 bps | 150 bps | 435 bps |
| Strike step at the 10th, 50th and 90th percentile of the quoted level | $100, $100, $200 | $500, $500, $1,000 | $2,000, $2,000, $3,000 |
| Rungs, same levels | 13, 15, 11 | 15, 17, 13 | 11, 13, 13 |
| Yes price step at the money | 0.18 | 0.16 | 0.22 |
| Settles outside the ladder, at most | 6.4% | 5.4% | 6.4% |
| Strike markets listed a year, one underlying | 131,400 | 6,205 | 676 |

ETH at $2,534 has these strike steps at the median level, and these rungs at the 10th, 50th and 90th
percentile levels:

| ETH | Hourly | Daily | Weekly |
|---|---|---|---|
| Strike step at the median level | $5 | $25 | $100 |
| Rungs, same levels as BTC's | 11, 15, 19 | 15, 17, 11 | 11, 15, 15 |

The count of strike markets is the cost of the ladder, because each is a market that the trading
server lists. The study assumed that a listed market stays in the trading server's state. The
trading server removes a binary market once its holders are paid at settlement, so the counts
measure listings, not the state that remains.

With hourly bets, the trading server would list 24 ladders a day for each of BTC and ETH. That is
131,400 strike markets a year for each market. Daily bets list 6,205 strike markets a year for each
market. At `alpha` 0.75, an hourly ladder has 9 rungs, with yes prices 35 cents apart. Hourly bets
would then list 78,840 strike markets a year for each market.

## Spread, cut-off and payout caps

**Spread.** The spread is the larger of two amounts, a base spread and twice the lag term. A spread
is a width. A client pays half of it above the mid on the way in, and sells back at half of it
below.

The base spread of a kind of expiry comes from the tail tables of every horizon that its bets pass
through. A weekly bet's tables are therefore the weekly, daily and hourly ones. For each table and
distance inside one deviation, the study averages the up and down shares of history beyond a strike,
so that the sample's drift is not priced. The base is twice the largest gap between that average and
a normal's price.

The proposed base is 3.5 cents for a daily bet and 3.5 cents for a weekly bet, for both BTC and ETH.

The lag term is what a client could win by acting on a move of the index that the quote has not yet
priced. It is the largest change of the whole quote, including the floors, for an index move of the
market's markout spread either way. The markout spread is the index move that a fill's price can lag
behind, as the launch configuration measures it. That move is 1.68 bps for BTC and 2.53 bps for ETH.
The width is twice the change, so that the half that the client pays covers it.

A binary near expiry is very sensitive. Take a BTC hourly bet at its median quoted level, with 15
minutes left to expiry. A one-basis-point move of the index then changes the price of a bet at the
money by 3.4 cents. The lag term therefore sets the spread there.

**Cut-off.** The trading server accepts no new bet after the cut-off. The study measures the lag
term at the money, at the median quoted level of each kind of expiry. The cut-off is the shortest
time before expiry at which twice that lag term is at most 10 cents. The cut-off is also no shorter
than the window.

A daily or weekly bet ends in the hour from 07:00 to 08:00. With at most an hour left, its quoted
level is the volatility index times the hourly bet's ratio and that hour's factor. The table gives
the width in cents, by minutes to expiry (`results/binary_cutoff.csv`):

| Level (points), minutes to expiry | 10 | 15 | 20 | 30 | 45 | 60 |
|---|---|---|---|---|---|---|
| BTC hourly, 5-minute window, at the 10th percentile level (18.5) | 20.3 | 15.4 | 12.9 | 10.2 | 8.2 | 7.0 |
| BTC hourly, at the median level (24.8) | 15.2 | 11.5 | 9.6 | 7.6 | 6.1 | 5.2 |
| BTC hourly, at the 90th percentile level (34.7) | 10.8 | 8.2 | 6.8 | 5.4 | 4.3 | 3.7 |
| ETH hourly, at the median level (38.1) | 14.9 | 11.2 | 9.4 | 7.4 | 6.0 | 5.1 |
| BTC daily, 30-minute window, at the median level of its last hour (21.3) |  |  |  | 14.4 | 9.1 | 7.2 |
| ETH daily, at the median level of its last hour (35.3) |  |  |  | 13.1 | 8.3 | 6.6 |
| BTC weekly, at the median level of its last hour (21.3) |  |  |  | 14.4 | 9.1 | 7.2 |

An hourly bet would be open for its first 40 minutes. Under the proposal, new daily and weekly bets
stop 45 minutes before their expiry. In the quietest tenth of hours, the spread at the cut-off is
wider, 12.9 cents for an hourly BTC bet. The quote therefore also rejects a bet whose spread would
be over 20 cents.

In history's quiet hours, the spread stays below that 20-cent limit at these cut-offs, but a
collapse in volatility would take it past the limit (`results/binary_refusal.csv`).

Under the study's proposal, a client can sell a bet back until the window starts. A sale is a trade
against the same quote. It also meets the same caps where it adds to the house's net payout.

The proposal applies the limit on a spread to a new bet, and leaves to the owner whether a sale back
is also rejected once the spread passes that limit. The trading server accepts neither purchases nor
sales from the cut-off, and accepts no trade while the spread is over its limit. The study's days
hold every bet to the window's end.

**Caps.** The study asks what clients could build under the caps, and what the house would lose on
its worst day, with both markets on the same days. A day is a 24-hour window of the index's history,
drawn from 48,000 hourly windows.

A day's loss is the change in the house's net asset value (NAV) over it. Each bet that the house has
sold is worth to it the price paid, less the bet's value now. A bet's value is its payout once
settled, and its mid price while open.

These series matter:

- the daily bet that settles in the day, and the next daily;
- the weekly bet open at the day's start, and on a Friday the next weekly.

Hourly bets are not among these series, because they are deferred.

Bets arrive at random times, as a Poisson process, on each series. The simulation takes the fills in
time order, and scales the flow to the largest size at which every fill leaves its series within the
caps. In the simulated day, the house does not hedge, and no client sells a bet back.

A bet is bought at the quote's price at its time, which includes the core, the floors and the
spread. A series that settles does so on the average of its window. Series that expire at the same
time share one random term in that average.

The simulated clients take yes or no with a directional preference that lasts all day. They also
tend to buy the cheaper side, and they favour strikes near the index. Two caps bound a series:

- the per-expiry cap, the most that the house can lose over all of an expiry's strikes, whichever
  way it settles;
- the per-strike cap, the most that a single strike's net payout can be.

Each pair of a market and a kind of expiry has its caps sized so that its standalone loss uses an
equal share of the budget. The caps scale together until the day's loss of both markets at the
99.9th percentile is 5% of NAV, the options' budget for one market (`results/binary_ratio.csv`):

- The per-expiry cap is what limits the simulated loss. A tighter per-strike cap only turns away
  volume at a strike, at the same risk. The proposal therefore sets the tightest per-strike cap that
  binds in at most 10% of series. That per-strike cap is 1.33 times the per-expiry cap. The
  per-strike cap binds in 2% of series at most. It keeps 99.8% of the volume that a per-strike cap
  of sixteen times the per-expiry cap allows.
- The caps move with the flow (`results/binary_cases.csv`). Across the eight flows tried, the
  per-expiry cap is 1.15% to 1.54% of NAV for BTC's daily bets, and 1.69% to 2.41% for its weekly
  bets.
- The proposal takes the lowest cap, so that the day's loss at the 99.9th percentile is within 5%
  under each flow. That loss is 3.6% to 5.0% (`results/binary_flows.csv`).
- A budget of 2.5% halves every cap, and a budget of 10% doubles them. **The budget is the
  binaries' own, and the options' loss comes on top of it.**

The base flow is the study's default mix among the eight flows. Each of the other seven changes one
of these properties of it (`results/binary_cases.csv`):

- how hard clients lean;
- their habit of buying the cheaper side;
- how much they favour near strikes;
- the number of trades.

At the proposed caps and the base flow, the day's result for both markets, as a share of NAV, is
this:

| Percentile | Median | 90th | 99th | 99.9th | 99.99th |
|---|---|---|---|---|---|
| Day's result | 0.3% profit | 1.1% loss | 2.8% loss | 4.1% loss | 5.1% loss |

BTC alone loses 2.6% at the 99.9th percentile, and ETH alone 2.5%.

Spread income would be about 0.33% of NAV a day if every series filled to its cap each day. That
figure assumes the flow above, with no sales back, and is not an estimate of revenue.

The simulated flow is uninformed. A series' lifetime loss is its payouts less the premiums collected
over its life. Against clients who bought the side that wins, the caps bound each series' lifetime
loss. Summed over every series that one day can hold, that loss is at most 11.2% of NAV.

**The caps do not bound a day's loss, which is measured from the bets' marks at the day's start.**
Consider a bet bought before the day at 0.90, and marked at 0.50 when the day starts. If the bet
pays, the house loses 0.50 USDC in the day, five times the 0.10 of cap that the bet used.

The payout ceilings of [the window](#the-settlement-window) are in dollars. A strike of a daily BTC
bet may pay at most $130,000, which is under the 1.54% per-strike cap for any NAV above $8.5M.

A weekly strike's ceiling is $740,000. Its own push would allow $1,000,000. The same push still
reaches two daily strikes, as [the offset grids](#the-offset-grids) describe, and their payout
ceilings come off that $1,000,000.

### The offset grids

An expiry's grid is its set of strikes. Every expiry has a grid of its own, offset so that a daily
push reaches no weekly strike. The weekly step is a whole multiple of the daily step. For BTC at the
median level, the weekly step is $2,000 and the daily step $500. The ladder stage rounds the weekly
step to such a multiple.

With both grids on round numbers, every weekly strike would also be a daily strike. A daily push
that flips the outcome at such a strike would then flip both the daily and the weekly bets there,
and pay both ceilings.

The weekly grid is therefore shifted by half a daily rung. Every weekly strike then lies half a
daily rung from the nearest daily strike. The study takes a daily push to move the settlement a
quarter of a daily rung, so a daily push reaches no weekly strike.

The study takes a weekly push to move the settlement a quarter of a weekly rung. Such a push still
sweeps up to 2 daily strikes around the weekly strike that it flips, whether the grid is shifted or
not. The weekly ceiling is therefore the cost of its push, less those daily ceilings. Everything
that one push flips pays no more than the push costs.

A weekly step is the whole multiple of the daily step that is nearest the round step that the weekly
expiry's own rule gives. The distance is between their logarithms, as for the round steps, and a tie
takes the larger. When a weekly expiry is listed, the daily strike step fixed with it holds for
every daily expiry of that week, whatever its own level. The shift therefore holds all week.

The daily strike step fixed at the weekly listing may be wider than the step that the current day's
own level would give. It then only widens that day's rungs. A narrower fixed step narrows them below
the spacing on which the daily ceiling was priced. That happens when the index rises past the step's
band in the middle of the week.

The daily ceilings therefore hold only while the index stays inside the fixed step's band for the
week, as the warning under [the settlement window](#the-settlement-window) says.

For steps given by hand that are not whole multiples, the `binproposal` stage nets the weekly
ceiling as if the grids coincide. The shift is `strike_offset_of_daily_rung_bps` in the proposal.
The house's simulated day lists its strikes on these grids (`opts/binhouse.py`).

### Hourly expiries

Hourly bets are not proposed. At a 5-minute window, their ceiling per strike is $11 for BTC and $110
for ETH. A rung of a few basis points is cheap to move against the depth of the two venues' books.
The shortest window that keeps a bad quote inside a quarter of a rung is 5 minutes.

A strike that can pay so little is too small for the hourly product that the study considered. A
longer window keeps less of the move's variance and changes more outcomes, as the table above shows.
The stages still compute the hourly rules (`results/binary_rules.json`). Listing hourly bets needs a
settlement source that is harder to move than two venues' books.

## The binary proposal

`results/binary_proposal.toml` holds the proposal, for the owner to confirm. Its section and key
names are a proposal too. An abridged copy of BTC's section follows:

```toml
[genesis.params.binaries]
price_tick_bps = 10

[[genesis.params.binaries.underlyings]]
symbol = "BTC-USD"
lag_move_tenth_bps = 17
atm_vol_floor_bps = 1000
atm_vol_ceiling_bps = 17500
max_step_per_minute_bps = 75
max_step_per_hour_bps = 650
staleness_ms = 600000
vol_ratio_by_life_bps = [[3600000, 5843], [86400000, 6626], [604800000, 7254]]
hour_factor_bps = [11449, 10268, 9181, 8225, 7623, 7873, 8003, 8421, 8822, 8453, 7929, 8493, 9933, 12276, 14599, 13090, 11063, 11528, 10461, 10352, 10167, 9336, 9504, 9253]

[[genesis.params.binaries.underlyings.tail_floors]]
life_ms = 3600000
up_bps = [[10000, 1750], [12500, 1320], [15000, 990], [17500, 760], [20000, 590], [25000, 370], [30000, 250], [35000, 170], [40000, 120]]
down_bps = [[10000, 1690], [12500, 1280], [15000, 980], [17500, 770], [20000, 600], [25000, 400], [30000, 260], [35000, 180], [40000, 130]]
# ... the daily and weekly tail floors

[[genesis.params.binaries.underlyings.expiries]]
kind = "daily"
life_ms = 86400000
settlement_window_ms = 1800000
cutoff_ms = 2700000
rung_spacing_sd_bps = 5000
strike_steps_tenths = [10, 20, 25, 50]
ladder_half_length_sd_bps = 25000
base_spread_bps = 350
max_spread_bps = 2000
max_strike_payout_tenth_bps = 1536
max_expiry_payout_tenth_bps = 1152
strike_offset_of_daily_rung_bps = 0
max_strike_payout_usdc = "130000"
# ... the daily and weekly expiries, and ETH-USD's section, in the same form
```

The proposed settings are these:

| | BTC daily | BTC weekly | ETH daily | ETH weekly |
|---|---|---|---|---|
| Settlement window | 30 minutes | 30 minutes | 30 minutes | 30 minutes |
| Cut-off | 45 minutes | 45 minutes | 45 minutes | 45 minutes |
| Base spread | 3.5 cents | 3.5 cents | 3.5 cents | 3.5 cents |
| Per-expiry cap, share of NAV | 1.15% | 1.69% | 1.14% | 1.60% |
| Per-strike cap, share of NAV | 1.54% | 2.26% | 1.53% | 2.14% |
| Per-strike ceiling | $130,000 | $740,000 | $130,000 | $410,000 |

The proposal fixes these choices, which the data does not:

- the rung spacing of half a deviation, and the ladder length of 2.5 deviations;
- the start of the floors at one deviation;
- the share of series in which a strike cap may bind, a tenth;
- the window, at most a sixth of a bet's life;
- the loss budget, 5% of NAV at the 99.9th percentile over a day for both markets together, and its
  equal split among the markets and kinds of expiry;
- the reach of a push, a quarter of a rung, and the length of a bad quote, a minute;
- the 10 cents that twice the lag term at the money may reach at the cut-off;
- the spread limit of 20 cents, past which a new bet is rejected;
- the books' refill, once a minute;
- the volatility index, and not the series' level, as the quote's base;
- the lag that a price may carry, which is the markout spread of a fill of a contract for difference
  (CFD).

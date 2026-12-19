<!-- prose-check -->
# Options calibration

This study sets the inputs that the options feature needs. The engine already derives each option
series' mark, but no series takes orders or settles yet.

- [Results](#results): [the volatility source](#the-volatility-source), [the smile](#the-smile),
  [bounds](#bounds-on-the-smile), [the house's book and its caps](#the-houses-book-and-its-caps),
  [the settlement average](#the-settlement-average), [the maths reference](#the-maths-reference),
  [the proposal](#the-proposal)
- [Binary options](#binary-options)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

The house is the account that takes the other side of every trade. The study sets these:

- where the house gets its volatilities;
- what bounds its smile;
- how large a book of options clients may build against it;
- how the settlement average behaves;
- how accurate the fixed-point maths must be.

In the study's design, the options are on BTC and ETH, with weekly and monthly expiries, and 6 to 10
strikes an expiry. They are European, and cash-settled at the underlying's index averaged over the
last 30 minutes. The house quotes each expiry from one smile of three parameters: the at-the-money
(ATM) volatility, a skew and a curvature.

The study rebuilds that smile for every expiry from five years of one venue's option trades. From
that history it measures the smile's bounds and steps, and the risk of the house's book. The values
in [the proposal](#the-proposal) are for the owner to confirm. The owner decides the launch values.
The production configuration, `config/production-genesis.toml`, holds none of the values for the
calls and puts.

Volatilities and spreads are in vol points, one point being one percentage point of annualised
volatility. A basis point (bps) is one hundredth of one percent.

A spread of 5.0 vol points for BTC and 6.5 for ETH covers the house's 99th-percentile loss on its
options book over one hour without hedging. The same spread does not cover that loss over a day.
That is the study's main finding. Either the house hedges its delta and gamma within the hour, or a
day's unhedged risk needs a spread that no client would pay.

Delta and gamma measure the book's exposure to the spot's moves, as
[the house's book](#the-houses-book-and-its-caps) describes. The proposed caps hold the loss at the
99.9th percentile of a 24-hour window to 5% of the house's net asset value (NAV).

The study also sizes yes/no bets on the same two markets, at daily and weekly expiries, and says why
not hourly ones ([binary options](#binary-options)). It sizes these:

- the short-dated volatility that the bets need;
- how jumps are priced;
- the settlement average;
- the strike ladder;
- the spread, cut-off and payout caps that hold the house's worst day to a loss budget.

## Results

### The volatility source

Deribit's public API serves BTC and ETH option chains, with each option's mark implied volatility
(IV), its bid and ask IV, and its Greeks. It also serves its 30-day volatility index (DVOL), and
every option trade since 2017, with the trade's IV and the index at the time.

Each call is a plain GET with no key. The documented limit for unauthenticated calls is 20 a second
per IP, and the study's few thousand calls at three a second met no limit.

Deribit is the only venue found with enough history to rebuild a surface. OKX, Bybit, Binance, Aevo
and Thalex serve live chains with no key, and no history.

[results/vol_source.md](results/vol_source.md) has the endpoints and the limits. The study pulled
the data by hand for research. It commits no raw data and no fits, only aggregate statistics:
quantiles, and step and gap tables. The house reads Deribit's 30-day volatility index for its
volatility level, and the bounds below apply to that level. The owner decided this on 6 December
2026.

### The smile

Each expiry's smile is `sigma(m) = ATM + skew * m + curvature * m^2`. Here
`m = ln(K / F) / (ATM * sqrt(T))` is the strike's distance from the forward, in standard deviations
of the expiry's own ATM volatility.

The smile is fitted to a two-hour window of every day's trades on two expiries:

- weekly: the nearest Friday expiry two to nine days out;
- monthly: the last-Friday expiry 20 to 45 days out.

That gives 3,667 BTC and 3,499 ETH fits. The parameters range as follows, in vol points, as the
median with the first and 99th percentiles:

| | ATM | Skew | Curvature |
|---|---|---|---|
| BTC weekly | 49.9 (27.5 to 105.4) | -1.9 (-13.0 to 3.1) | 2.8 (1.1 to 7.9) |
| BTC monthly | 52.2 (32.0 to 98.2) | -1.8 (-12.5 to 2.3) | 3.0 (1.4 to 7.0) |
| ETH weekly | 64.9 (28.1 to 130.0) | -2.4 (-16.1 to 3.5) | 3.6 (1.5 to 9.5) |
| ETH monthly | 65.9 (29.4 to 126.8) | -2.3 (-16.5 to 3.1) | 3.6 (1.8 to 9.3) |

The curvature is positive on more than 99% of days, so a quadratic smile is a fair shape. The skew
is mildly negative on most days, and falls to -25 or worse on a crash day. The full quantiles are in
`results/level_quantiles.csv` and `results/shape_quantiles.csv`.

### Bounds on the smile

| Bound | BTC | ETH | History against it |
|---|---|---|---|
| ATM level floor | 20 points | 20 points | lowest ATM seen 22.1 (BTC weekly) and 23.2 (ETH weekly); no hits in 53,000 observations each |
| ATM level ceiling | 200 points | 250 points | highest ATM seen 166.4 (BTC index) and 212.1 (ETH weekly); no hits |
| Step per minute | 1.75 points | 1.75 points | 11 of 267,312 minutes (BTC) and 17 of 267,316 (ETH) |
| Step per hour | 20 points | 22.5 points | 2 of 2,223 hours (BTC) and 1 of 1,575 (ETH) |
| Staleness | 10 minutes | 15 minutes | the weekly ATM level moves at most 4.4 (BTC) and 4.2 (ETH) points in that time in 999 of 1,000 windows |

The floor is the lowest ATM seen, rounded down to a multiple of 5. The ceiling is the next
multiple of 25 above 1.1 times the highest. Neither would therefore ever have fired.

`results/level_hits.csv` gives the share of history under each tighter floor, and over each ceiling.
A 30-point floor would have bound on 3% of BTC days, and a 125-point ceiling on 0.3%.

The steps are the 99.99th percentile of a minute's change, and the 99.9th of an hour's. In six
months, 11 minutes would have been clamped, and about one hour in 45 days. The house would therefore
have lagged a real spike by a few minutes, and caught up.

The per-minute step scales the volatility index's minute change by 2.2 (BTC) and 2.1 (ETH). That is
the ratio of the weekly ATM level's hourly change to the index's, at the 99th percentile. The
conversion is rough, because the fits' estimation noise sits in the numerator, and the weekly level
is not observed per minute. The per-hour step is the weekly fits' own change between consecutive
hours.

The staleness limit is the longest age whose 99.9th-percentile drift in the weekly ATM level stays
under the proposed spread, below. It is a drift limit, not an outage limit. The history cannot show
how often the house's own feed would have stopped.

The gap between consecutive near-ATM weekly trades points to how thin a trade-built surface is. It
exceeded 10 minutes in 6% of gaps on BTC, and 15 minutes in 5% of gaps on ETH
(`results/staleness_gaps.csv`). The house reads quotes, which update far more often than trades do.

### The house's book and its caps

The Monte Carlo draws 12,000 books a currency. Each book has these parts:

- three expiries: a weekly with 0.1 to 7 days left, the next weekly, and a monthly with 7 to 45
  days;
- eight strikes an expiry;
- 60 client trades on average, of which 80% are buys, over out-of-the-money (OTM) calls and puts.
  The house is short what clients buy.

Each book is scaled to the point where the first of the three caps binds. It is then held for a
window with no hedging, through a random historical window of the spot's move and the volatility
index's. It also takes residual shocks to each smile parameter.

The caps are shares of house NAV, sized so that the loss at the 99.9th percentile of a 24-hour
window is 5% of NAV. Delta is the book's exposure to the spot, gamma is how fast delta changes with
the spot, and vega is the book's exposure to volatility. Delta, gamma and vega each take an equal
third of the loss at the 99.9th-percentile move. That move is 15% in BTC and 22% in ETH, and a
weekly ATM move of 48 and 58 points.

At those moves, the three caps together would lose 10.6% of NAV (BTC) and 12.2% (ETH). The Monte
Carlo finds 5%, because the three moves seldom coincide, and a book seldom sits at all three caps.

| Cap, as a share of NAV | BTC | ETH |
|---|---|---|
| Net delta, in dollars of the underlying | 23.4% | 18.3% |
| Net gamma, dollar gamma: the change in net delta for a 1% move, as gamma times spot squared over 100 | 3.09% | 1.65% |
| Net vega, per vol point | 0.073% | 0.069% |
| Binds first: delta, gamma, vega | 27%, 62%, 11% | 23%, 73%, 3% |

The spread is the vol points that a client pays per vega traded. It is set so that the spread on the
vega that built the book covers the loss quantile over the window. It is measured on the books at
the proposed 24-hour caps, over each window's own shocks:

| Unhedged window | BTC at 99% | BTC at 99.9% | ETH at 99% | ETH at 99.9% |
|---|---|---|---|---|
| 1 hour | 4.9 | 13.7 | 6.1 | 17.7 |
| 4 hours | 11.2 | 24.7 | 13.2 | 31.7 |
| 24 hours | 32.8 | 68.8 | 41.3 | 93.4 |

Scaling the caps up or down does not change the spread, because the loss and the vega traded scale
together with the book. Only the mix of the flow, and the window, change it.

At a spread of 5 to 6.5 points, the book is covered for an hour unhedged, not a day. That is the
finding for the owner. Either the house hedges its delta and gamma within the hour, or a day's
unhedged risk needs a spread that no one will pay.

The proposal takes the one-hour window at 99%, rounded up to half a point: 5.0 points for BTC and
6.5 for ETH. At the proposed caps, the loss over that hour at the 99.9th percentile is 1.0% of NAV
in both currencies (`results/house_cases.csv`).

The cap study is the [cap calibration](../cap-calibration/README.md), whose hourly bars this study
also reads. `results/house_cases.csv` repeats the run for these cases:

- 60% and 95% buyers;
- calls only;
- the cap study's 102 weeks of hours alone;
- budgets of 2.5% and 10%;
- a stress move at the 99.5th percentile instead of the 99.9th.

The caps are proportional to the budget. A stress move at the 99.5th percentile lowers BTC's delta
cap by 19%, and raises its gamma cap by 8%. That is the size of the sampling error in a tail read
off about 2,000 independent days.

Gamma binds in 62% (BTC) and 73% (ETH) of paths. Gamma risk is not a vega risk, so a spread in vol
points is a rough yardstick for it.

### The settlement average

The study took 714 settlements at 08:00 UTC, from Coinbase one-minute candles of BTC-USD and
ETH-USD. For BTC, a 30-minute average differs from the last print by 0.065% of spot at the median,
and 0.50% at the 99th percentile. For ETH, it differs by 0.077% and 0.63%. The largest gap is 0.79%
(BTC) and 1.11% (ETH).

Take a BTC call struck at the spot a day before settlement. Its payoff differs by 0.048% of spot on
average between the two measures. It is in the money on one measure and not the other on 1.8% of
settlements. `results/settlement_payoffs.csv` has the strikes from -10% to +10%.

One bad quote moves a single print by its size divided by the number of sources, which is two. It
moves the average by that amount, times its duration over 30 minutes:

- a 10% error on one of two sources, held 60 seconds, moves the print by 5% and the average by
  0.17%;
- held 10 minutes, it moves the print by 5% and the average by 1.7%.

The tape's largest one-minute range inside a settlement window was 2.7% of spot (BTC) and 2.3%
(ETH). That sets a plausible size for a bad print. With a single source left (`min_sources` unmet),
the single print takes the whole error, and the average twice what these figures give.
`results/settlement_bad_quote.csv` has the grid.

### The maths reference

The reference is mpmath 1.3.0 at 60 digits (`exp`, `log`, `erfc`), with Black-Scholes written on a
unit forward at rate zero. `vectors/math_vectors.json` holds known answers over the domain that the
proposal's bounds imply. Each answer is a decimal string to 18 places, and the engine's nine-decimal
raw value rounded half to even:

| Function | Vectors | Domain |
|---|---|---|
| exp | 245 | -30 to 30 |
| ln | 186 | 0.001 to 1,000 |
| normal CDF | 463 | -40 to 40, dense from -10 to 10 |
| call and put | 622 each | volatility 0.2 to 2.5, T from one minute to 45 days, strikes from 0.0013 to 778 of the forward, out to 12 standard deviations either side |

The call and put grid runs six volatilities by seven expiries, all distinct: one minute, ten
minutes, one hour, one day, a week, 30 days and 45 days. `vectors.score` returns the worst absolute
error of a candidate against them. The study's tests show that the harness passes float64, and fails
a coarse CDF.

The targets are 1e-9 on a unit-spot call price, and 1e-7 on the CDF. The engine's `Fixed` has nine
decimals, so the price target is one unit in the last place. A fixed-point implementation meets it
only by carrying extra digits internally.

### The proposal

`results/proposal.toml` holds the proposal, for the owner to confirm. The section and key names are
a proposal.

```toml
[genesis.params.options]
settlement_window_ms = 1800000

[[genesis.params.options.underlyings]]
symbol = "BTC-USD"
atm_vol_floor_bps = 2000
atm_vol_ceiling_bps = 20000
max_step_per_minute_bps = 175
max_step_per_hour_bps = 2000
staleness_ms = 600000
vol_spread_bps = 500
net_delta_cap_tenth_bps = 23360
net_gamma_cap_tenth_bps = 3087
net_vega_cap_tenth_bps = 73

[[genesis.params.options.underlyings]]
symbol = "ETH-USD"
atm_vol_floor_bps = 2000
atm_vol_ceiling_bps = 25000
max_step_per_minute_bps = 175
max_step_per_hour_bps = 2250
staleness_ms = 900000
vol_spread_bps = 650
net_delta_cap_tenth_bps = 18306
net_gamma_cap_tenth_bps = 1647
net_vega_cap_tenth_bps = 69
```

The caps are in tenths of a basis point of NAV, rounded down. The proposal fixes three owner choices
that the data does not:

- the loss budget, 5% of NAV at the 99.9th percentile over 24 hours;
- the window that the spread covers, one hour at the 99th percentile, which also sets the staleness
  limit;
- the equal split of the budget among delta, gamma and vega.

## Binary options

A binary is a bet that pays one USDC if the index settles at or above a strike, and nothing
otherwise. It is bought at a price between 0 and 1, and sold back at the live price less the spread.

[results/binary_options.md](results/binary_options.md) gives the evidence for each value below, for
BTC-USD and ETH-USD at daily and weekly expiries. Hourly expiries are analysed and deferred. The
production configuration holds these values as its launch values, which the owner has yet to
confirm.

- **The quote** is the 30-day volatility index times a ratio that makes the median move a normal's.
  That ratio rises with the life that a bet has left, from 0.58 to 0.73 for BTC and from 0.62 to
  0.80 for ETH. A factor for the hours of the day that the bet has left also multiplies the quote.
  Those factors run from 0.76 to 1.46 for BTC, and 0.75 to 1.47 for ETH.
- The quote does not use the daily series' own level, which is 16% to 62% wider.
- The tails are not a normal's. A yes price is floored at history's share of moves that far, from
  one deviation out. At three deviations, a normal prices a yes at 0.13 cents, a 0.13% chance. In
  history, 2% of moves went that far.
- **The settlement window** is the options' 30 minutes for daily and weekly bets. An hourly bet
  would need 5 minutes. That is the shortest window under which a bad quote that the engine admits
  moves the average by at most a quarter of a rung.
- **The spread** is the larger of two amounts. One is a base of 3.5 cents. The other is twice what a
  client could win by acting on a move of the index that the quote has not yet priced.
- No bet is taken after a cut-off, 45 minutes before a daily or weekly expiry. The cut-off is the
  shortest time before expiry at which the spread at the money is at most 10 cents at the median
  level. Nearer to expiry, the spread is wider.
- **The ladder** has rungs half a deviation of the bet's life apart, as round numbers, out to 2.5
  deviations either side. At the median level, that is 17 rungs for BTC's daily and 13 for its
  weekly.
- Each expiry has a grid of its own. The weekly step is a whole multiple of the daily step, and the
  weekly grid is shifted by half a daily rung. A daily push therefore reaches no weekly strike.
- **The caps** per expiry are 1.14% to 1.15% of NAV for daily bets, and 1.60% to 1.69% for weekly
  ones. The cap per strike is 1.33 times that.
- Both markets are sized together on the same days, to the lowest of eight flows. The day's loss at
  the 99.9th percentile then stays within 5% of NAV under each flow.
- The cost of sweeping the venues' books bounds a strike's payout in dollars below that cap. It does
  so for any NAV above $8.5M on a daily BTC bet.
- **Hourly expiries** are not proposed. At a 5-minute window, their per-strike ceilings are $11 for
  BTC and $110 for ETH, too small to list.
- **The price.** The window and ceilings hold for a band of index prices around the price at which
  they were derived. `run.py ladder --spot BTC=<price> --spot ETH=<price>` derives them again at
  another price. A refresh takes effect from the next weekly's listing.

The values, for the owner to confirm, are in `results/binary_proposal.toml`:

| | BTC daily | BTC weekly | ETH daily | ETH weekly |
|---|---|---|---|---|
| Settlement window | 30 minutes | 30 minutes | 30 minutes | 30 minutes |
| Cut-off | 45 minutes | 45 minutes | 45 minutes | 45 minutes |
| Base spread | 3.5 cents | 3.5 cents | 3.5 cents | 3.5 cents |
| Per-expiry cap, share of NAV | 1.15% | 1.69% | 1.14% | 1.60% |
| Per-strike cap, share of NAV | 1.54% | 2.26% | 1.53% | 2.14% |
| Per-strike ceiling | $130,000 | $740,000 | $130,000 | $410,000 |

## Method

**Surfaces.** For each day from 10 April 2021, the study fits the trades between 12:00 and 14:00 UTC
on each tenor class's expiry. The fit is by iteratively reweighted least squares, with a Huber loss
and weights of the square root of the trade's size, with the size capped at 5 contracts. It uses
trades within 2.5 standard deviations of the forward, with the moneyness scale iterated on the
fitted ATM level.

A fit needs 12 trades, 4 strikes, and 3 trades within half a standard deviation of the forward. Fits
with a root-mean-square error over 10 points are dropped, as a market moving inside the window. That
dropped 20 of 7,186 fits.

Every seventh day is fetched whole. On those days, a fit an hour for the weekly class gives the
hourly steps, and the gaps between near-ATM trades give the quote ages.

**Bounds.** The bounds come from these sources:

- percentiles of the fitted ATM series and the index;
- steps from the index's one-minute history, from 21 May 2026, all that the venue keeps, and its
  hourly history, scaled to the weekly class by the ratio above;
- drift by age, from the same minute history.

**The book.** `opts/house.py` documents the paths. Prices are Black-76 on the spot, with the smile
clipped to 3 standard deviations. Greeks are bumped through the pricing function.

The shocks over the window are a random historical window of the spot's log return and the index's
change. They come from the cap study's hourly bars, read in place, joined to Coinbase hourly candles
back to April 2021. That gives 48,240 windows.

Each class's ATM shock is its regression slope on the index times the index's change, plus a
residual. The slope is 1.53 for
BTC's weekly and 0.87 for its monthly, and 1.59 and 0.87 for ETH. Skew and curvature shocks are
resampled from same-expiry day-to-day changes.

The residual, skew and curvature shocks are scaled by the square root of the window over a day. The
spot and index shocks are not scaled, because each is already taken over a window of that length.
One triple of residual, skew and curvature is drawn a class, so the two weeklies move together. The
caps come from the equal-loss sizing in `house.size_caps`, scaled to meet the budget.

**The settlement.** The study takes 08:00 UTC each day over the cap study's 102 weeks. It compares
the close of the minute before 08:00 with the mean of the 30 closes ending there.

**Binary options.** The daily series' ATM level is the median IV of the trades within one standard
deviation of the forward. It is weighted by the square root of the trade's size, with the size
capped at 5. It is taken for each 08:00 expiry and bucket of hours to expiry, from at least 8 trades
with 5 within the deviation.

The moves are sums of 1, 24 and 168 hourly returns, over the 30-day index at the window's first
hour. The returns come from the cap study's bars joined to Coinbase's hourly candles, 2021 to 2026.

The core ratio is the median absolute move over 0.6745, one for each UTC hour for the hourly
horizon. A tail share is the fraction of moves beyond k core deviations. A floor is that share
rounded up to a tenth of a cent.

The settlement tables use the minute candles of both markets over 102 weeks. They cover these:

- expiries every hour, at 08:00 each day, and at 08:00 each Friday;
- the average against the last print;
- the share of strikes whose answer flips;
- the range of every minute, for a bad quote.

A push moves the index by a number of basis points, its depth. Its cost is the slippage of walking
both venues' books by the depth, or one venue's book by twice the depth. Each walk is priced on the
thinner side of that venue's thinnest snapshot.

The house's day is `opts/binhouse.py`, which documents the paths, and `opts/stage_binhouse.py` the
sizing. It runs over 20,000 windows, with both markets on the same ones and the seed fixed.

## Data and sources

- Deribit public API (`www.deribit.com`, `history.deribit.com`): option trades, 3.85 million BTC and
  2.93 million ETH in the pulled windows. Also the volatility index, hourly from 2021-04-10 and per
  minute from 2026-05-21.
- Coinbase Exchange public candles: one-minute BTC-USD and ETH-USD over the cap study's hours
  (2024-10-28 to 2026-10-12), and hourly candles before them.
- `research/cap-calibration/data/derived/hourly_bars.npz`, read in place.
- Deribit trades on the daily series, from 2023-01-01: 884,000 on BTC and 574,000 on ETH. They come
  from the two-hour windows, and the six hours before each 08:00 expiry.
- Coinbase's and Kraken's public order books for BTC-USD and ETH-USD, a snapshot of each every 15
  minutes. The snapshots hold the full Coinbase book, and 500 levels a side of Kraken's.
- `results/vol_source.md`: the endpoints and the other venues. Raw pulls are in `data/raw/`, and the
  fits in `data/derived/`. Git ignores both.

## Limits

- The smile is fitted to trades, which are sparse near the wings and away from the money. Quotes
  would be better, and the venue keeps no history of them.
- Each trade's forward is the index with no carry. The monthly ATM level is therefore read a little
  off, by the funding basis.
- The step per minute and the staleness drift rest on the volatility index, a 30-day measure. They
  are scaled to the weekly class by a ratio measured on hourly fits.
- Six months of minute data hold fewer extreme events than five years. The hourly figures use all
  five years.
- Residual shocks are independent of the spot's move, so the skew does not fall with spot as it does
  in a sell-off. That understates the loss on puts.
- Intra-hour paths are not simulated. The hour's close is the window's end.
- The client mix is assumed: Poisson flow, log-normal sizes, 80% buys, and weights on near strikes
  and the shorter expiries. The caps and the spread move with it, as the cases table shows. The
  first live weeks should replace it.
- The spread covers one window's loss from the spread paid on one build-up of the book. A book that
  turns over earns it again, so the true cover is larger. The spread also ignores the half-spread
  that the house gives up hedging.
- Gamma binds the book in most paths. A listing rule that stops opening strikes in the last hours
  would change the caps, and the study does not model one.
- The smile is sticky-moneyness. A spot shock moves each strike's standardised moneyness, and so its
  volatility. The book's gamma and the loss depend on that convention.
- The 99.9th-percentile moves behind the caps and steps rest on about 2,000 independent days. The
  study samples them as 48,240 overlapping windows, one starting each hour. The 99.5% case in
  `house_cases.csv` shows how sensitive the results are to that percentile.
- The per-hour step rests on two exceedances in each currency. The per-minute step rests on six
  months of data.
- The minute index series has a few dozen missing minutes, and windows that span one are skipped.
  About 40% of its minute changes are exactly zero, so its low quantiles are quantised.
- The settlement figures use Coinbase alone. The engine's index averages two venues.
- The reference maths is verified against an independent integral and against put-call parity in the
  tests, not against a second library.
- The binary quote's ratios and floors are fitted to the history against which they are read, and
  the BTC sample drifts up. The tails are therefore in-sample.
- By year, the shares of the hourly moves beyond one deviation run from 13% to 20%. The base spread
  does not cover a change of regime.
- The daily series' level was scaled to the core, and tried on the series' own last hours. It
  finishes beyond one deviation 19% to 34% of the time, against the table's 17%, from 125 to 619
  estimates a bucket. A quote on that level needs its own table.
- The shortest bucket, under half an hour to expiry, holds 43 BTC and 20 ETH estimates, and the tape
  is thin there. The weekly tails rest on 286 independent weeks and 102 Friday settlements.
- A push's cost is the sweep of a visible book. The payout ceilings and the settlement window rest
  on three assumptions:
  - the books refill at least once a minute;
  - a push that flips a strike moves the index a quarter of a rung;
  - a bad quote lasts a minute.
- The snapshots are 8 books over 15:34 to 17:20 UTC on one day. Asian hours, when books are
  thinnest, are not sampled. The lag term uses the markout spread of a CFD fill, which a binary may
  not share.
- The house's day fills every series to its cap, every day, with no hedging and no sell-backs. That
  sets the spread income that it reports for those flows. It sets no ceiling on revenue, since
  sell-backs release capacity and collect the spread again.
- The 99.9th percentile of the loss rests on about 2,000 independent days. A bet is taken at a
  uniformly random time in its open life. The flow's lean, longshot habit and sizes are assumed.
- The caps take the lowest of eight such flows, and none of them trades on information. The caps
  bound each series' loss from the premiums that it collected, not a day's loss, which also takes
  the marks at its start. Against clients who trade on information, the caps give no bound on the
  day's loss.
- **The simulation of the house's day understates a daily bet's loss in its last hour, because of
  the simplifications below.** It simplifies in these ways:
  - The averaging inside an hour is a Brownian bridge on the core volatility. One noise serves
    every kind of series that ends at an hour.
  - The strikes lie on the proposal's grids: round steps, the weekly step a multiple of the daily,
    and the weekly grid shifted. They lie at one reference price, with the index's place against
    the lattices drawn at random. The ladder is a fixed number of rungs, not the price's own steps
    along a path.
  - A bet struck with under an hour left is quoted at the hourly ratio and floors, which were
    measured at one hour.
  - A jump at a random moment inside an hour, and one after the cut-off, are not modelled. Each
    fill draws its own point of the bridge.
  - The settlement average is taken over the log path. It differs from the arithmetic one by about
    a basis point for an hour's move of 10%.
- The series' own level, which the next hours' moves follow more closely, is not a quote input.

## Re-running

From a virtualenv outside the repo with Python 3.12 or later, in this directory:

```shell
python -m venv ../../../venvs/options-calibration
. ../../../venvs/options-calibration/bin/activate
pip install -r requirements.txt

python -I fetch.py dvol
python -I fetch.py trades --currency BTC     # about an hour a currency, run under nice
python -I fetch.py trades --currency ETH
python -I fetch.py index
python -I fetch.py hours
python -I run.py smiles && python -I run.py bounds && python -I run.py house
python -I run.py settle && python -I run.py proposal && python -I run.py mathvec
python -I -m pytest tests
```

The binary options use the two-hour windows alone, from 2023-01-01, the last hours of each daily
series and the order books. A pull that also fetched whole days gives the same results, since the
stages read the windows only.

The block that follows comes after the `dvol`, `index` and `hours` pulls, and after `run.py smiles`
above it. Live books give different figures from the committed ones. The books are taken over hours,
so start them first:

```shell
python -I fetch.py depth --snapshots 24 --every 900 &
DEPTH=$!
python -I fetch.py short --currency BTC && python -I fetch.py short --currency ETH
python -I fetch.py trades --currency BTC --from 2023-01-01 --windows-only
python -I fetch.py trades --currency ETH --from 2023-01-01 --windows-only
python -I run.py smiles
wait $DEPTH   # the books take six hours
python -I run.py shortvol && python -I run.py ladder && python -I run.py window
python -I run.py binrules && python -I run.py binhouse && python -I run.py binproposal
```

The window and the payout ceilings hold for a band of index prices around the price at which they
are derived. That price is the last candle of the cap study's bars, and does not follow the market.

When the index leaves the band (`spot_band_low_usd` and `spot_band_high_usd` in
`results/binary_rules.json`), give the current price and derive them again, in this order. The
quote, the tails and the house's caps do not depend on the price.

```shell
python -I run.py ladder --spot BTC=<price> --spot ETH=<price>
python -I run.py binrules && python -I run.py binproposal
```

Each `<price>` is that market's current index price in USD. The ladder records the price that it was
given in `results/ladder.json` (`spot_given`).

A refresh takes effect from the next weekly's listing. Until then, the week's dailies keep the step
with which they were listed. That step's window and ceilings hold only inside the band that it was
derived for.

**Above the top of the band, pushing the index across a strike costs less than the payout ceilings
assume. A client could then win more from the push than the push costs.**

The pulls need the network and no key, at about three requests a second. Each stage is deterministic
given the pulls, since the Monte Carlo seeds are fixed. The tests need no pulled data.

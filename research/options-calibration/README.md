# Options calibration

This study sets the inputs that the options feature (#640) needs before any of it is built: where the house
gets its volatilities, what bounds its smile, how large a book of options clients may build against it, how
the settlement average behaves, and how accurate the fixed-point maths must be. The options are on BTC and ETH
with weekly and monthly expiries, 6 to 10 strikes an expiry, European and cash-settled at the underlying's
index averaged over the last 30 minutes. The house quotes each expiry from one smile of three parameters: the
at-the-money (ATM) volatility, a skew and a curvature.

The study rebuilds that smile for every expiry from five years of one venue's option trades, and reads its
bounds, steps and the book's risk off the history. The values in [the proposal](#the-proposal) are for the
owner to confirm; nothing here is applied. Volatilities and spreads are in vol points, one point being one
percentage point of annualised volatility, and a basis point (bps) is one hundredth of one percent.

- [Results](#results): [the volatility source](#the-volatility-source), [the smile](#the-smile),
  [bounds](#bounds-on-the-smile), [the house's book and its caps](#the-houses-book-and-its-caps),
  [the settlement average](#the-settlement-average), [the maths reference](#the-maths-reference),
  [the proposal](#the-proposal)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

### The volatility source

Deribit's public API serves BTC and ETH option chains with each option's mark IV, bid and ask IV and Greeks,
its 30-day volatility index (DVOL), and every option trade since 2017 with the trade's IV and the index at the
time. Each call is a plain GET with no key; the documented limit for unauthenticated calls is 20 a second per
IP, and the study's few thousand calls at three a second met none. It is the only venue found with enough
history to rebuild a surface: OKX, Bybit, Binance, Aevo and Thalex serve live chains with no key and no
history.

Deribit's Exchange Membership Terms (13 August 2026), clause 2.10, read:

> The use of market data and/or derived data is for personal use only. You are not allowed to aggregate,
> resell, publish, forward or in any other way process market data and/or derived data (except for personal
> use) without prior written approval from us.

Clause 27.1(i) adds that a member will not "conduct any systematic or automated data collection activities
(including without limitation scraping, data mining, data extraction and data harvesting) on our systems".
The study found no separate data licence or commercial data agreement on Deribit's sites. The two other
venues whose terms the study could read are stricter in words: Derive's Data Usage Policy (30 June 2026)
allows "personal or internal trading, risk management, account monitoring, research and operational use" and
bars use "in connection with any trading service, brokerage, exchange, venue, data product, index,
benchmark"; OKX's API Agreement (28 July 2026, 9.4) allows "personal, non-commercial trading and account
management purposes" and says public availability "does not grant any right to redistribute, resell, or
commercially exploit that data". [results/vol_source.md](results/vol_source.md) has the endpoints, the limits,
every quote and the venues whose terms could not be read. Whether the house may use a venue's feed is the
owner's call; this study only pulled it for research and commits none of it. If the answer is no, the house
quotes from its own surface, with the level taken from realised volatility, and the bounds below apply to it
unchanged.

### The smile

Each expiry's smile is `sigma(m) = ATM + skew * m + curvature * m^2`, where `m = ln(K / F) / (ATM *
sqrt(T))` is the strike's distance from the forward in standard deviations of the expiry's own ATM
volatility. Fitted to a two-hour window of every day's trades on the nearest Friday expiry two to nine days
out (weekly) and the last-Friday expiry 20 to 45 days out (monthly), 3,667 BTC and 3,499 ETH fits, the
parameters range as follows (vol points; the median, with the first and 99th percentiles):

| | ATM | Skew | Curvature |
|---|---|---|---|
| BTC weekly | 49.9 (27.5 to 105.4) | -1.9 (-13.0 to 3.1) | 2.8 (1.1 to 7.9) |
| BTC monthly | 52.2 (32.0 to 98.2) | -1.8 (-12.5 to 2.3) | 3.0 (1.4 to 7.0) |
| ETH weekly | 64.9 (28.1 to 130.0) | -2.4 (-16.1 to 3.5) | 3.6 (1.5 to 9.5) |
| ETH monthly | 65.9 (29.4 to 126.8) | -2.3 (-16.5 to 3.1) | 3.6 (1.8 to 9.3) |

The curvature is positive on 99% of days, so a quadratic smile is a fair shape; the skew is mildly negative
on most days and falls to -25 or worse on a crash day. The full quantiles are in
`results/level_quantiles.csv` and `results/shape_quantiles.csv`.

### Bounds on the smile

| Bound | BTC | ETH | History against it |
|---|---|---|---|
| ATM level floor | 20 points | 20 points | lowest ATM seen 22.1 (BTC weekly) and 23.2 (ETH weekly); no hits in 53,000 observations each |
| ATM level ceiling | 200 points | 250 points | highest ATM seen 166.4 (BTC index) and 212.1 (ETH weekly); no hits |
| Step per minute | 1.75 points | 1.75 points | 11 of 267,000 minutes (BTC) and 17 (ETH) |
| Step per hour | 20 points | 22.5 points | 2 of 2,223 hours (BTC) and 1 of 1,575 (ETH) |
| Staleness | 5 minutes | 15 minutes | the weekly ATM level moves at most 2.9 (BTC) and 4.2 (ETH) points in that time in 999 of 1,000 windows |

The floor is the lowest multiple of 5 not above the lowest ATM seen, and the ceiling the next multiple of 25
above 1.1 times the highest, so neither would ever have fired. `results/level_hits.csv` gives the share of
history under each tighter floor and over each ceiling: a 30-point floor would have bound on 3% of BTC days and
a 125-point ceiling on 0.3%. The steps are the 99.99th percentile of a minute's change and the 99.9th of an
hour's: 11 minutes in six months, and about one hour in 45 days, would have been clamped, so the house would
have lagged a real spike by a few minutes and caught up. The per-minute step scales the volatility index's
minute change by 2.2, the ratio of the weekly ATM level's hourly change to the index's at the 99th
percentile; the weekly level is not observed per minute. The per-hour step is the weekly fits' own change
between consecutive hours.

The staleness limit is the longest age whose 99.9th-percentile drift in the weekly ATM level stays under the
proposed spread (below). It is a drift limit, not an outage limit: the history cannot show how often the
house's own feed would have stopped. As a pointer to how thin a trade-built surface is, the gap between
consecutive near-ATM weekly trades exceeded 5 minutes 12% of the time on BTC and 15 minutes 5% of the time on
ETH (`results/staleness_gaps.csv`); the house reads quotes, which update far more often than trades do.

### The house's book and its caps

The Monte Carlo draws 12,000 books a currency. Each has three expiries (a weekly with 0.1 to 7 days left, the
next weekly and a monthly with 7 to 45 days), eight strikes an expiry, 60 client trades on average of which 80%
are buys (the house is short what clients buy), over OTM calls and puts. It is scaled to the point where the
first of the three caps binds, and held for a window with no hedging, through a random historical window of
the spot's move and the volatility index's, plus residual shocks to each smile parameter.

The caps are shares of house NAV, sized so that the loss at the 99.9th percentile of a 24-hour window is 5%
of NAV, with delta, gamma and vega each taking an equal third of the loss at the 99.9th-percentile move
(15% in BTC, 22% in ETH, and a weekly ATM move of 48 and 58 points):

| Cap, as a share of NAV | BTC | ETH |
|---|---|---|
| Net delta, in dollars of the underlying | 27.4% | 19.0% |
| Net gamma, the change in delta for a 1% move | 3.62% | 1.71% |
| Net vega, per vol point | 0.086% | 0.073% |
| Binds first: delta, gamma, vega | 27%, 62%, 11% | 23%, 73%, 3% |

The spread is the vol points a client pays per vega traded so that the spread on the vega that built the
book covers the loss quantile over the window:

| Unhedged window | BTC at 99% | BTC at 99.9% | ETH at 99% | ETH at 99.9% |
|---|---|---|---|---|
| 1 hour | 3.9 | 9.7 | 5.2 | 12.3 |
| 4 hours | 9.5 | 23.0 | 13.0 | 30.8 |
| 24 hours | 27.3 | 58.3 | 40.3 | 92.5 |

A spread is independent of the caps, because the loss and the vega traded scale together with the book, so
cutting caps cannot buy cover. At a spread of 4 to 5 points the book is covered for an hour
unhedged, not a day. That is the finding for the owner: either the house hedges its delta and gamma within the
hour, or a day's unhedged risk needs a spread no one will pay. The proposal takes the one-hour window at 99%,
4.0 points for BTC and 5.5 for ETH. `results/house_cases.csv` repeats the run for a 1 and 4-hour window,
60% and 95% buyers, calls only, the cap study's 102 weeks of hours alone, and budgets of 2.5% and 10%; the
caps move roughly in proportion to the budget, from 0.5 to 2 times the base. Gamma binds in 62% (BTC) and 73% (ETH) of paths, and gamma risk
is not a vega risk, so a spread in vol points is a rough yardstick for it.

### The settlement average

On 714 settlements at 08:00 UTC, Coinbase one-minute candles of BTC-USD and ETH-USD, a 30-minute average
differs from the last print by 0.065% of spot at the median and 0.50% at the 99th percentile for BTC (0.077%
and 0.63% for ETH); the largest gap is 0.79% (BTC) and 1.11% (ETH). An at-the-money option's payoff differs
by 0.048% of spot on average, and its in-the-money status by which measure is used on 1.8% of settlements
(BTC call). `results/settlement_payoffs.csv` has the strikes from -10% to +10%.

One bad quote moves a single print by its size divided by the number of sources (two) and the average by that
times its duration over 30 minutes: a 10% error on one of two sources held 60 seconds moves the print by 5%
and the average by 0.17%; held 10 minutes, by 5% and 1.7%. The tape's largest one-minute range inside a
settlement window was 2.7% of spot (BTC) and 2.3% (ETH), which sets a plausible size for a bad print.
With a single source left (`min_sources` unmet), the single print takes the whole error and the average
twice what these figures give. `results/settlement_bad_quote.csv` has the grid.

### The maths reference

The reference is mpmath 1.3.0 at 60 digits (`exp`, `log`, `erfc`), with Black-Scholes written on a unit
forward at rate zero. `vectors/math_vectors.json` holds known answers, each as a decimal string to 18 places
and as the engine's nine-decimal raw value rounded half to even, over the domain the proposal's bounds imply:

| Function | Vectors | Domain |
|---|---|---|
| exp | 245 | -30 to 30 |
| ln | 186 | 0.001 to 1,000 |
| normal CDF | 463 | -40 to 40, dense from -10 to 10 |
| call and put | 622 each | volatility 0.2 to 2.5, T from one minute to 45 days, strike -12 to 12 standard deviations from the forward |

The call and put grid runs six volatilities by seven expiries from one minute to 45 days. `vectors.score`
returns the worst absolute error of a candidate against them, and the study's tests show the harness passes
float64 and fails a coarse CDF. The targets are 1e-9 on a unit-spot call price and 1e-7 on the CDF; the engine's
`Fixed` has nine decimals, so the price target is one unit in the last place, which a fixed-point
implementation meets only by carrying extra digits internally.

### The proposal

`results/proposal.toml`, for the owner to confirm; the section and key names are a proposal.

```toml
[genesis.params.options]
settlement_window_ms = 1800000

[[genesis.params.options.underlyings]]
symbol = "BTC-USD"
atm_vol_floor_bps = 2000
atm_vol_ceiling_bps = 20000
max_step_per_minute_bps = 175
max_step_per_hour_bps = 2000
staleness_ms = 300000
vol_spread_bps = 400
net_delta_cap_tenth_bps = 27434
net_gamma_cap_tenth_bps = 3626
net_vega_cap_tenth_bps = 85

[[genesis.params.options.underlyings]]
symbol = "ETH-USD"
atm_vol_floor_bps = 2000
atm_vol_ceiling_bps = 25000
max_step_per_minute_bps = 175
max_step_per_hour_bps = 2250
staleness_ms = 900000
vol_spread_bps = 550
net_delta_cap_tenth_bps = 19020
net_gamma_cap_tenth_bps = 1712
net_vega_cap_tenth_bps = 72
```

The caps are in tenths of a basis point of NAV, rounded down. The proposal fixes three owner choices that the
data does not: the loss budget (5% of NAV at the 99.9th percentile over 24 hours), the window the spread
covers (one hour at the 99th percentile) and the equal split of the budget among delta, gamma and vega.

## Method

**Surfaces.** For each day from 10 April 2021 the trades between 12:00 and 14:00 UTC on each tenor class's
expiry are fitted by iteratively reweighted least squares (a Huber loss, weights the square root of size
capped at 5 contracts), on trades within 2.5 standard deviations of the forward, with the moneyness scale
iterated on the fitted ATM level. A fit needs 12 trades, 4 strikes and 3 within half a standard deviation of
the forward; fits with a root-mean-square error over 10 points (20 of 7,200) are dropped as a market moving
inside the window. Every seventh day is fetched whole, and on those days a fit an hour for the weekly class
gives the hourly steps, and the gaps between near-ATM trades give the quote ages.

**Bounds.** Percentiles of the fitted ATM series and the index; steps from the index's one-minute history
(from 21 May 2026, all the venue keeps) and hourly history, scaled to the weekly class by the ratio above;
drift by age from the same minute history.

**The book.** `opts/house.py` documents the paths. Prices are Black-76 on the spot, with the smile clipped to
3 standard deviations. Greeks are bumped through the pricing function. The shocks over the window are a
random historical window of the spot's log return and the index's change, from the cap study's hourly bars
(read in place) joined to Coinbase hourly candles back to April 2021, 48,240 windows; each class's ATM
shock is its regression slope on the index (1.53 for BTC's weekly, 0.87 for the monthly; 1.59 and 0.87 for
ETH) plus a residual, and skew and curvature shocks are resampled from same-expiry day-to-day changes, all
scaled by the square root of the window over a day. The caps come from the equal-loss sizing in
`house.size_caps`, scaled to meet the budget.

**The settlement.** 08:00 UTC each day over the cap study's 102 weeks: the close of the minute before 08:00
against the mean of the 30 closes ending there.

## Data and sources

- Deribit public API (`www.deribit.com`, `history.deribit.com`): option trades (3.85 million BTC, 2.93 million
  ETH in the pulled windows) and the volatility index, hourly from 2021-04-10 and per minute from 2026-05-21.
- Coinbase Exchange public candles: one-minute BTC-USD and ETH-USD over the cap study's hours (2024-10-28 to
  2026-10-12) and hourly candles before them.
- `research/cap-calibration/data/derived/hourly_bars.npz`, read in place.
- `results/vol_source.md`: the terms and the other venues. Raw pulls are in `data/raw/` and the fits in
  `data/derived/`; git ignores both, since the terms above limit what may be republished.

## Limits

- The smile is fitted to trades, which are sparse near the wings and away from the money; quotes would be
  better, and the venue keeps no history of them. Each trade's forward is the index with no carry, so the
  monthly ATM level is read a little off by the funding basis.
- The step per minute and the staleness drift rest on the volatility index, a 30-day measure, scaled to the weekly
  class by a ratio measured on hourly fits. Six months of minute data hold fewer extreme events than five
  years; the hourly figures use all five.
- Residual shocks are independent of the spot's move, so the skew does not fall with spot as it does in a
  sell-off, which understates the loss on puts. Intra-hour paths are not simulated: the hour's close is the
  window's end.
- The client mix is assumed: Poisson flow, log-normal sizes, 80% buys, weights on near strikes and the
  shorter expiries. The caps and the spread move with it (the cases table), and the first live weeks should
  replace it.
- The spread covers one window's loss from the spread paid on one build-up of the book. A book that turns
  over earns it again, so the true cover is larger; the spread also ignores the half-spread the house gives up
  hedging.
- Gamma binds the book in most paths. A listing rule that stops opening
  strikes in the last hours would change the caps; the study does not model one.
- The settlement figures use Coinbase alone; the engine's index averages two venues.
- The reference maths is verified against an independent integral and against put-call parity in the tests,
  not against a second library.

## Re-running

From a virtualenv outside the repo with Python 3.12 or later, in this directory:

```shell
python -m venv ../../../venvs/options-calibration
../../../venvs/options-calibration/bin/pip install -r requirements.txt
python -I fetch.py dvol
python -I fetch.py trades --currency BTC     # about an hour a currency, run under nice
python -I fetch.py trades --currency ETH
python -I fetch.py index
python -I fetch.py hours
python -I run.py smiles && python -I run.py bounds && python -I run.py house
python -I run.py settle && python -I run.py proposal && python -I run.py mathvec
python -I -m pytest tests
```

The pulls need the network and no key, at about three requests a second. Each stage is deterministic given
the pulls (the Monte Carlo seeds are fixed), and the tests need no pulled data.

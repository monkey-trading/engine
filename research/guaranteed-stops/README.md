<!-- prose-check -->
# Guaranteed stops

A guaranteed stop closes a position at its level even when the price gaps through it. The house is
the engine's own account, which takes the other side of every client trade. The house charges a
premium only if the stop triggers. It pays the difference between the level and the market's price,
the shortfall.

This study measures that shortfall for each launch market. It proposes a premium, a minimum
distance, a stress widening and caps for the house's gap exposure. The design under study does these
things:

- it charges each market a base premium at its minimum distance, plus a slope per basis point of
  distance up to a maximum distance;
- it offers the stop on every launch market, including the US shares;
- it widens a per-market minimum distance under stress;
- it caps the house's worst-case shortfall per market and in total, below the level at which stress
  level 1 starts;
- it fills the stop exactly at its level.

Under protocol version V102 and later, the engine's guaranteed stop takes this slope and maximum
distance when a market's listing names them. A listing that names no slope keeps one flat premium,
and one that names no maximum distance leaves the distance unlimited. The engine widens both the
minimum and the maximum distance under stress.

The study proposes premiums from 4.5 bps (EUR-USD) to 97 bps (WTI) and 179 bps (MSFT), charged only
on a trigger. The minimum distances run from 20 bps in FX to 300 bps in WTI, 400 to 500 bps for the
most volatile shares, and 750 bps for MSFT.

A premium held at its minimum-distance value is a median 10% below cost at the next priced distance.
Its median is 77% below cost at the distance where it is furthest below, so the premium rises with
the distance. The slope is 474 to 3,276 milli in 32 markets, and 1 in MSFT and META, up to a maximum
distance of 250 to 1,000 bps. One milli is 0.0001 bps of premium per bp of distance.

The caps are 0.20 to 0.26 of each market's exposure cap (0.52 for MSFT), and 0.204 of the total.
When a quarter of positions carry a stop, those caps hold the worst week since 2016 to 1.9% to 3.5%
of NAV. The production configuration takes this study's premiums, distances, slopes, stress
multiples and caps, in the engine's own fields and measures. Nothing in the engine reads these
files.

- [Results](#results)
- [Method](#method)
- [Data and sources](#data-and-sources)
- [Limits](#limits)
- [Re-running](#re-running)

## Results

Rates are in basis points (bps), where one basis point is one hundredth of one percent. A distance
is how far the level sits from the entry price, as a share of that price. A shortfall, a premium and
a cap are shares of the stop's entry notional. Each file named below is in `results/`, and `run.py`
names the stage that writes it. `results/report.md` holds every table.

### The proposal

`results/proposal.toml` holds these values in the genesis's format. A stop is offered between its
minimum and maximum distance.

The base premium is the cost per trigger at the minimum distance, of a book in which a quarter of
the stops are timed to the next closure. The rest of that book's stops are opened at random. The
loading for tail error applies to that shortfall cost only. The premium then adds, unloaded, the
closing spread that the fill at the level forgoes, and is rounded up to a tenth of a basis point.

The minimum distance is chosen among the distances that the data prices at or above the market's
`min_level_distance_bps`. It is the smallest of them at which the premium is within a third of the
distance.

Beyond the minimum distance, the premium rises with the distance `d` in bps, in tenths of a basis
point, in the form proposed for the engine:
`premium(d) = premium_tenth + ceil(slope_milli x (d - min distance) / 1000)`. Here `premium_tenth`
is the base premium in tenths of a basis point. The slope is the least at which the premium, with
25% added, covers the cost per trigger at every priced distance up to the maximum.

The maximum distance is the widest at which the sloped premium is within a third of the distance and
within 1,000 bps. It is also no wider than the last distance priced without a gap from the minimum
distance. `slope.csv` holds both, the priced distances each rests on, and the maximum distance that
a premium held at its base would allow.

A cap is a share of house NAV with a dollar floor, the form of the exposure caps, each rounded down.
The proposed cap equals the market's exposure cap times the ratio in `caps_market.csv`.

| Market | Premium | Min distance | Slope, milli | Max distance | Random entries | Gap-timed | Cap, bps of NAV | Cap floor, $M |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| BTC-USD | 8.1 | 30 | 2127 | 1000 | 8.0 |  | 611 | 6.43 |
| ETH-USD | 11.5 | 50 | 938 | 1000 | 11.4 |  | 411 | 3.65 |
| SOL-USD | 11.8 | 50 | 735 | 1000 | 11.7 |  | 203 | 1.14 |
| EUR-USD | 4.5 | 20 | 1555 | 400 | 2.9 | 40.6 | 1178 | 2.35 |
| GBP-USD | 4.9 | 20 | 791 | 250 | 3.3 | 44.7 | 1213 | 2.42 |
| USD-JPY | 6.6 | 20 | 1006 | 400 | 5.1 | 33.5 | 1180 | 2.36 |
| AUD-USD | 5.9 | 20 | 1998 | 300 | 3.5 | 48.3 | 1137 | 2.27 |
| US500 | 12.6 | 50 | 2997 | 750 | 9.8 | 75.8 | 1303 | 4.64 |
| US100 | 11.4 | 50 | 1837 | 1000 | 8.1 | 76.5 | 1284 | 4.57 |
| US30 | 16.1 | 50 | 2673 | 500 | 12.3 | 105.2 | 1153 | 2.30 |
| JP225 | 13.8 | 50 | 1158 | 1000 | 7.9 | 98.7 | 1160 | 2.32 |
| XAU-USD | 13.7 | 50 | 1221 | 1000 | 10.1 | 78.1 | 774 | 2.58 |
| XAG-USD | 30.6 | 100 | 1277 | 1000 | 21.2 | 175.3 | 719 | 2.39 |
| WTI | 97.0 | 300 | 1807 | 1000 | 64.9 | 515.4 | 673 | 2.24 |
| AAPL | 47.5 | 150 | 2141 | 1000 | 44.4 | 149.5 | 226 | 0.71 |
| MSFT | 179.0 | 750 | 1 | 1000 | 177.7 | 301.4 | 524 | 1.65 |
| NVDA | 53.8 | 175 | 1323 | 1000 | 47.4 | 194.8 | 214 | 0.68 |
| AMZN | 62.0 | 200 | 3077 | 1000 | 58.5 | 191.1 | 237 | 0.75 |
| GOOGL | 45.4 | 150 | 802 | 1000 | 42.3 | 151.2 | 229 | 0.72 |
| META | 133.3 | 400 | 1 | 1000 | 129.2 | 329.0 | 238 | 0.76 |
| TSLA | 77.1 | 250 | 500 | 1000 | 70.5 | 259.7 | 234 | 0.74 |
| AVGO | 97.9 | 300 | 3276 | 1000 | 95.5 | 260.3 | 238 | 0.76 |
| BRK.B | 23.1 | 75 | 2896 | 500 | 20.8 | 80.6 | 214 | 0.68 |
| JPM | 46.3 | 150 | 1794 | 1000 | 43.3 | 147.5 | 218 | 0.69 |
| V | 29.9 | 100 | 2066 | 1000 | 26.8 | 107.0 | 215 | 0.68 |
| MA | 40.9 | 125 | 1569 | 750 | 38.0 | 126.8 | 220 | 0.70 |
| LLY | 54.9 | 175 | 1173 | 1000 | 52.6 | 164.3 | 225 | 0.71 |
| JNJ | 18.8 | 75 | 561 | 500 | 17.0 | 78.0 | 220 | 0.70 |
| XOM | 32.4 | 100 | 474 | 750 | 28.6 | 114.1 | 217 | 0.69 |
| WMT | 27.1 | 100 | 1250 | 1000 | 24.7 | 103.5 | 220 | 0.69 |
| COST | 21.2 | 75 | 1402 | 750 | 19.1 | 80.3 | 224 | 0.71 |
| NFLX | 166.1 | 500 | 2326 | 750 | 161.5 | 370.0 | 240 | 0.76 |
| AMD | 133.3 | 400 | 2439 | 1000 | 129.5 | 351.9 | 223 | 0.71 |
| ORCL | 126.6 | 400 | 2705 | 750 | 124.7 | 313.0 | 228 | 0.72 |

The two columns before the caps are the loaded cost per trigger at the minimum distance, before
rounding up. The first assumes that every stop was opened at random, and the second that every stop
was timed to the next closure. For the shares, the gap-timed column is not loaded by the tail ratio,
because it comes from the daily history from 2016.

The total cap over all markets is 4,074 bps of NAV with a floor of $12.4M. That is 0.204 of the
total exposure cap's 20,000 bps and $61M.

Under stress the minimum distance is a multiple of the normal one, by asset class
(`stress_widening.csv`). Level 2 is never narrower than level 1.

| Class | Level 1 | Level 2 |
| --- | --- | --- |
| Crypto | 7 | 15 |
| FX | 2 | 2.5 |
| US indices | 15 | 15 |
| Commodities | 10 | 10 |
| US shares | 2 | 2.5 |

The multiple is the one at which the cost per trigger, divided by the distance, is back within a
third after the hours that the stress levels act in. Each class takes the median across its markets.

A market with no priced distance that meets it takes the grid's widest, 10%. Those markets are US30,
WTI, AMZN and NFLX at both levels, and SOL-USD, AVGO and ORCL at level 2. That lifts crypto's level
2 median from 12.5 to 15, and the shares' from 2.25 to 2.5.

In the study's design, a stop is refused at a level when the widened minimum is wider than the
market's proposed maximum distance (`slope.csv`). It is also refused when no distance that the data
price meets the share, since the grid's widest is then only a lower bound.

Take each market's own widening. At level 1 it refuses 0 of 3 crypto markets, 0 of 4 FX, 1 of 4
indices, 1 of 3 commodities and 2 of 20 shares. At level 2 they are 1, 0, 1, 1 and 4. By the
class multiples above, which the proposal uses, they are 0, 0, 1, 1 and 3 at both levels. Those
markets are US30, WTI, MSFT, NFLX and ORCL (`stress_widening.csv`).

The engine differs here. It widens the maximum distance by the same stress multiple as the minimum
(`guaranteed_stop/request.rs`), so it still offers these stops under stress.

### Gaps and jumps

`gaps.csv` gives each market's downside and upside gap quantiles by closure kind, with the number of
observations. `jumps.csv` counts hours whose range is at least six times the market's median.

- **FX, indices, metals and WTI** have 102 weekend gaps each in the hourly window, from 28 October
  2024 to 12 October 2026. They have 1 to 31 overnight gaps: FX 1 to 6, the indices 18 to 21, the
  metals 18 and WTI 31.
- **Their weekend gaps down.** The 99th percentile weekend gap down is 43 to 103 bps in FX, and 174
  to 227 bps in the indices. It is 145 bps in gold, 269 bps in silver and 538 bps in WTI. The
  largest down is 124 bps in FX, 246 bps in the indices, 361 bps in silver and 566 bps in WTI.
- **Their weekend gaps up.** Up, WTI's largest weekend gap is 1,904 bps, and silver's 585 bps.
- **The long history** (`tail_ratio.csv`) has 359 to 552 Friday-to-later closes in each of these
  markets, and 1,473 to 2,162 daily moves. On weekends, the long history's 99th percentile of the
  move across a closure, over all its dates, is 0.85 to 1.68 times its 99th percentile on the hourly
  window's dates. On other days it is 0.75 to 1.32 times.
- **The highest weekend ratios** are US30's (1.68), AUD-USD's (1.45) and GBP-USD's (1.37).
- **The shares' ratio** is of the gap across any closure, whether a night, a weekend or an earnings
  release, from 2,712 gaps. It is 0.66 to 1.41, highest for BRK.B (1.41), MA (1.37) and TSLA (1.24).
- **What the shares' ratio loads.** The shares' ratio loads their random-entry cost, which the
  two-year window supplies. It does not load their gap-timed cost, which the daily history from 2016
  supplies. Every other market with closures has its gap-timed cost loaded too. Crypto, which has no
  closures, has a random-entry cost alone. A market's loading uses its larger ratio, never below 1,
  and 20 markets' loading is above 1.
- **Crypto** has no closures. Its 715 daily moves in the window and 2,257 to 3,347 since listing set
  the ratio, 1.27 to 1.69, and its jump hours are 33 to 49 a year.
- **US shares** have 2,623 to 2,711 overnight gaps each from 2016, outside earnings releases. Of
  those gaps, 476 to 487 are weekends, and the gaps exclude dividends and splits. A share's 99th
  percentile overnight gap down is 178 to 608 bps, and its largest 1,985 bps.
- **Earnings releases.** An earnings release's gap is far larger. The 99th percentile down is 120 to
  3,020 bps, and the largest 3,519 bps. The median share's mean absolute earnings gap is 380 bps,
  against 66 bps on other nights.
- **The releases counted.** EDGAR gives 34 to 49 releases a share, 89 for TSLA and one for XOM (see
  [Limits](#limits)).
- **Intraday jumps.** In the hourly window, jump hours a year are 26 for EUR-USD, 36 for gold, 49
  for BTC-USD, 63 for WTI, 79 for US500 and 8 for AAPL.

### What a stop costs

`stops.csv` holds these figures for each market, mode, side and distance:

- the number of entries and triggers;
- the chance of a trigger within the hold, and the triggers per day held;
- the share of triggers that were gaps or jumps;
- the mean shortfall given a trigger, and its bootstrap 90th percentile.

A cell with fewer than 8 triggers is not priced. A stop held up to five days from a random hour
triggers per day held at these rates:

| Stop | Triggers per day held | Mean shortfall given a trigger | Gaps and jumps' share of triggers |
| --- | --- | --- | --- |
| BTC-USD long, 30 bps | 1.50 | 3.0 bps | 1% |
| EUR-USD long, 20 bps | 0.39 | 1.6 bps | 6% |
| US500 long, 50 bps | 0.31 | 6.1 bps | 11% |
| XAU-USD long, 50 bps | 0.53 | 5.8 bps | 5% |
| WTI long, 300 bps | 0.11 | 38.4 bps | 19% |
| AAPL long, 150 bps | 0.13 | 28.7 bps | 20% |

The premium that makes expected income equal expected cost does not depend on the trigger rate. With
a premium `P` charged on a trigger, income per stop is `P` times the chance of a trigger. Cost is
that chance times the mean shortfall. `P` therefore equals the mean shortfall given a trigger, plus
the closing spread. The trigger rate sizes the premium income and the cost of a book, not the price.

### The premium and the loading

The loading takes the 90th percentile of the mean shortfall given a trigger over 400 resamples of
the weeks, which keeps the clustering of gaps within a week. It then multiplies by the long
history's tail ratio of the market, never below 1 (`premium_curves.csv`, `premium.csv`).

The bootstrap prices the error in the window's gaps. The ratio prices a window that was quieter or
noisier than the 10 years behind it. The loading is not a fitted tail. Beyond the largest gap in the
data, the study states no cost.

The premium depends on how many stops are timed to a gap. A trader who opens a stop just before a
closure meets that closure's gap and nothing else, so each trigger costs more than a random entry's.
Which traders do so is not in the data. The proposal takes a quarter of the stops.
`premium_selection.csv` gives the minimum distance and premium at 0, 10%, 25%, 50% and 100%:

| Market | None | 10% | 25% (proposed) | 50% | All |
| --- | --- | --- | --- | --- | --- |
| EUR-USD | 20 / 2.9 | 20 / 3.4 | 20 / 4.5 | 30 / 7.1 | 150 / 49.9 |
| US500 | 20 / 5.7 | 30 / 8.5 | 50 / 12.6 | 75 / 18.9 | 300 / 86.9 |
| XAU-USD | 30 / 7.5 | 30 / 9.1 | 50 / 13.6 | 75 / 20.6 | 400 / 109.7 |
| BTC-USD | 30 / 8.0 | 30 / 8.0 | 30 / 8.0 | 30 / 8.0 | 30 / 8.0 |

Each cell is the minimum distance in bps and the premium in bps. Crypto has no closures, so the
share does not move it.

A book in which every stop is timed to a gap needs a larger minimum distance. It is 7.5 times the
proposed one for EUR-USD, 6 times for US500 and 8 times for gold. These classes' minimum distances
therefore depend on that assumption more than on any other.

At the proposed minimum distance, a gap-timed stop costs 5 to 9 times the premium in FX, the
indices, the metals and WTI. In the shares it costs 1.7 to 4.2 times the premium, at 78 to 370 bps.
A stop timed to an earnings release costs 205 to 711 bps, 1.7 to 11 times the premium.

A gap-timed stop triggers only on the reopening's gap, and a random one is mostly an ordinary move.

`premium_sensitivity.csv` gives each market's minimum distance and premium at the share of the
distance the premium may cost: 15%, 20%, 25%, one third (proposed) and 50%. A looser share lowers
the minimum distance, from 125 bps at 15% to 20 bps at 50% for US500.

At 25%, five shares (AMZN, AVGO, NFLX, AMD and ORCL) have no distance that the data prices at which
the premium is within the share. At 15%, 12 markets have none, including US30, silver, WTI and AAPL.
At 50%, every market has one.

### The premium at other distances

The cost per trigger rises with the distance. A trigger at a wider distance is more often a gap or a
jump, and less often an ordinary move that costs a quote's overshoot. A premium fixed at the minimum
distance therefore charges less than cost for wider stops, not more.

Against the cost at the next priced distance, that premium is 41% below to 42% above, with a median
of 10% below. At the wider priced distance where it is furthest below cost, it is 97% below to 42%
above, with a median of 77% below.

Four shares (MSFT, JPM, V and XOM) have a wider priced distance where the premium is above cost. The
excess is up to 42% for MSFT, 55% for XOM and, at one cell, 208% for V. `premium.csv` holds these as
`overcharge_at_next`, `worst_undercharge` and `worst_overcharge`, where a positive number means that
the premium exceeds the cost.

The proposal therefore lets the premium rise with the distance from the premium at the minimum
distance (`slope.csv`, `run.py slope`). For a candidate maximum distance, the slope is the least at
which the premium times 1.25 covers the loaded cost per trigger at every priced grid distance. Those
distances run from the minimum distance to the candidate. The slope is never below 0.0001 bps of
premium per bp, and is expressed as `premium_slope_milli`, rounded up.

The maximum distance is the widest candidate, within the run of priced distances, at which the
sloped premium is within a third of the distance and within 1,000 bps. A market with no such
candidate keeps its minimum distance as its maximum, at a slope of 1.

| Class | Slope, milli | Maximum distance, bps |
| --- | --- | --- |
| Crypto | 735 to 2,127 | 1,000 |
| FX | 791 to 1,998 | 250 to 400 |
| US indices | 1,158 to 2,997 | 500 to 1,000 |
| Commodities | 1,221 to 1,807 | 1,000 |
| US shares | 1 to 3,276 | 500 to 1,000 |

Against the maximum distance a premium held at its base allows (`fixed_premium_max_distance_bps`),
32 of 34 markets can be offered at wider stops and none at narrower. MSFT and META stay at 1,000
bps. The loaded cost at each of their priced distances is at most 1.25 times the base premium, so
the least slope covers it.

Twenty-one markets reach 1,000 bps, the grid's widest distance. Eleven end at the last distance
priced without a gap from their minimum: the four FX markets, US30, BRK.B, MA, JNJ, XOM, COST and
US500. NFLX and ORCL end at 750 bps. Their sloped premiums at 1,000 bps, 375.3 and 357.9 bps, would
exceed a third of the distance.

The premium at the maximum is 29% to 33% of the distance in US500, BRK.B, NFLX, ORCL, AMZN and AVGO.
A market's maximum rests on 1 to 13 priced grid distances beyond its minimum (median 9). WTI has 4,
MSFT 1, META 3, NFLX 1 and ORCL 2. The premium at twice the minimum distance is in `report.md`'s
sloped premium table.

### Caps

`caps_market.csv` gives each market's cap as a ratio of its exposure cap. A cap on guaranteed-stop
notional is the exposure cap times `w x u x G / h`, never above 1. The terms are these:

- `u` is level 1's utilisation of 80%;
- `w` is the share of level 1's acceptance that the stops may use, 25%;
- `G` is the market's worst gap on record, scaled by its tail ratio;
- `h` is that gap less the minimum distance.

Level 1 starts when exposure reaches 80% of a cap. From ordinary positions at that level, the house
therefore already accepts a loss of 80% of the cap times the worst gap.

A book at its cap loses `h` per unit of notional in that gap, a quarter of the loss that ordinary
positions at level 1 take. Three quarters of level 1's acceptance therefore remains for ordinary
exposure.

`h` is close to `G` when the minimum distance is small, so every ratio is between 0.20 and 0.26, but
for MSFT's 0.52. MSFT's 750 bps minimum distance leaves a worst shortfall of 38% of its worst gap.
The caps are therefore about a fifth to a quarter of the exposure caps.

- **Worst gaps** are the largest in the hourly window, and in the shares' daily history, times the
  tail ratio. `caps_market.csv` gives them as simple returns.
- **The worst gaps' range.** Down, they run from 114 bps (GBP-USD) to 2,966 bps (NFLX, an earnings
  gap). BTC-USD's is 1,622 bps, from 11.4% in one hour in October 2025, as a log return. Up, they
  reach 3,752 bps for AMD and 3,216 bps for ORCL.
- **The total cap** uses the launch book's market mix. The mix is the cap study's volume weights
  over the 34 launch markets, which is 50.5% BTC-USD and 22.7% ETH-USD. Over the launch mix, the
  worst week since 2016 is week 11 of 2020. In that week, a stop at each minimum distance would cost
  3,173 bps of notional, against 3,232 bps for an ordinary position. The total cap is 0.204 of the
  total exposure cap, which keeps that week's cost within the same quarter of level 1's acceptance.
- **Joint weeks** (`caps_joint_weeks.csv`). The worst 12 weeks since 2016 begin with 2020 W11 (3,173
  bps of notional), 2021 W20 (1,550), 2017 W37 (1,448), 2018 W03 (1,447) and 2022 W45 (1,402).
  Crypto, whose closure-free day moves stand in for gaps, supplies most of the weight.
- **As a share of NAV** (`caps_nav.csv`). Take a book in which a quarter of the positions carry a
  stop, held to the caps, on each market's worse side. In its worst week since 2016, it loses 3.5%
  of NAV at $30.5M, 2.4% at $61M, and 1.9% from $122M to $1B.
- **In the hourly window.** In the hourly window's worst week, which counts crypto's worst hour each
  week, the same book loses 1.3% at $30.5M, 0.8% at $61M and 0.6% above that.
- **The caps bind at every NAV.** The book would otherwise hold $15.2M to $256.9M of guaranteed-stop
  notional, against $5.2M to $130.1M held at the caps.

## Method

### Stops and shortfall

`gstops/sim.py` opens a stop at the close of an open step and watches it, step by step, until it
triggers or the hold ends. Hourly bars give 17,136 steps a market from 28 October 2024. The shares'
daily bars give one step a day from 2016.

A stop at distance `d` below the entry (above, for a
short) triggers at a step that opens past the level, as a gap, or whose low reaches it. The
shortfall is the level less the price the index shows, as a share of the entry price, in one of
three ways:

- **Gap**: the step opens past the level, and the shortfall is the open's distance past it.
- **Jump**: the step's range is at least six times the market's median, and its low is past the
  level. The whole excursion counts as one tick, an upper bound on what a continuous move costs.
- **Session**: an ordinary move through the level. The index is past the level by the overshoot of a
  Brownian path monitored at the quotes, `0.5826 sigma sqrt(dt)` (Siegmund's correction). The study
  takes the 1 second that `max_age_ms` allows between quotes. It takes `sigma` from the step's own
  range and the crypto grids' ratio of measured to Brownian 1-second moves, 0.58.

Entries come in three modes:

| Mode | Entries | Hold |
| --- | --- | --- |
| Random | Every open step | Up to five days |
| Gap-timed | The last open step before each closure of 3 hours or more | To the reopening, where it triggers on the gap only |
| Earnings-timed | The share's session before each earnings release | To that session, on the gap only |

A closure is a run of closed steps. A closure of under 3 hours is the futures' daily break. A
closure of 3 to 40 hours is an overnight. A closure of 40 hours or more with a Saturday inside is a
weekend, a long weekend at 80 hours. A closure of 40 hours or more without a Saturday is a holiday.

### Premium

For each market and distance, `gstops/stops.py` sums triggers, shortfalls and days by calendar week
(Monday to Sunday) for each side. A resample of weeks therefore keeps a week's gaps together, and an
entry's overlap with the next.

The mean shortfall given a trigger is the sum of shortfalls over the sum of triggers. The bootstrap
resamples the weeks 400 times, seed 636. A cell is priced when it has 8 triggers and 90% of the
resamples have any. A market takes the dearer side.

The gap-timed and earnings-timed costs are pooled, because a market has about 100 closures. A
distance past the usual gap therefore meets too few triggers.

A class is FX, the indices, the commodities or the shares. Each class is simulated at distances that
are multiples, from 0.25 to 16, of each member's own closure-gap standard deviation. The class's
shortfalls are divided by that standard deviation, and the members' week sums add.

A market's cost at a distance is the pooled cost at that distance over its own standard deviation,
interpolated in the logarithm of the distance, times the standard deviation. Pooling assumes that a
class's gaps have one shape in their own units.

A book can mix gap-timed stops, in the share `selection`, with random ones. Its premium is the
trigger-weighted mean of the two costs:
`(selection x p_gap x cost_gap + (1 - selection) x p_random x cost_random) / (selection x p_gap + (1 - selection) x p_random)`.
Income is the premium times the triggers, and cost is the sum of each mode's chance times its cost.

Where the gap-timed cost is not priced, it keeps its last priced cost and chance, so a distance
beyond the data is not cheaper.

The minimum distance is the first distance in `sim.DISTANCES` at or above the market's
`min_level_distance_bps` whose loaded premium is within 33.3% of it.

### Slope and maximum distance

For market `m`, `base` is its premium rounded up to a tenth of a basis point. `loaded(d)` is its
loaded cost per trigger at each grid distance, from the 25% mixture that the premium uses
(`premium_curves.csv`). It is unpriced where the data price none.

Take a candidate maximum `D` on the grid, reached through contiguous priced distances from the
minimum distance. The slope is the least `s` with `base + s x (d - dmin) >= loaded(d) / 1.25` at
every priced grid distance `d` in `(dmin, D]`, and at least 0.0001. It is expressed as
`premium_slope_milli = ceil(10,000 x s)`, at least 1.

The sloped premium is checked in the proposed engine form,
`base_tenth + ceil(slope_milli x (d - dmin) / 1000)`. `D` qualifies when that is within a third of
`D` and within 1,000 bps. The maximum distance is the widest qualifying `D`, with the slope fitted
for it. `gstops/slope.py` holds the fit, and `tests/test_slope.py` checks it on synthetic curves.

### Stress widening

For each market, `stage_stress` takes the 98th percentile (level 1) and the 99.5th percentile (level
2) of the ranges of the market's open steps. An entry qualifies at a level when the range of its
step, or of one of the three steps before it, reaches the level's percentile. These entries fall in
the hours after a fast move. Level 1 of the launch parameters fires in under 2% of open hours.

`stage_stress` then divides the mean shortfall given a trigger in those hours by the normal one at
each distance. An unpriced ratio takes the median of the priced ones. It multiplies the loaded
shortfall by that ratio where it exceeds 1, adds the closing spread, and finds the minimum distance
again.

The multiple is that distance over the normal one. A market with none priced takes the grid's
widest, 10%, and the class takes the median, rounded up to a half. The study refuses a stop at a
level when its widened minimum is above the market's maximum distance from `slope.csv`. It also
refuses one when no distance that the data prices meets the share, since the grid's widest is then
only a lower bound.

### Largest gaps

`gstops/events.py` sets each share's earnings gaps in the window against its whole history. It also
prices one share again, MSFT, with its three largest closure gaps in the window left out one at a
time and together (`stage_events`). Every other result stays as committed. The run shows which
events set the share's minimum distance.

### Caps

`gstops/caps.py` and `stage_caps` take the worst gap on record each way for each market, from its
closures, or from its worst hour for crypto. They scale it in log terms by the market's tail ratio,
and convert it to a simple return. The shares' gaps are not scaled, because their daily history is
long enough. `h` is that gap less the minimum
distance, on the worse side. The cap is `w x u x G / h` times the exposure cap, at most that cap.

For the joint weeks, `weekly_tables` finds each market's largest shortfall in each ISO week at its
minimum distance. In the hourly window it uses the exact closure gaps. Over the long history it uses
the shares' exact daily gaps, and the daily closes of the rest.

A daily close's return across a closure overstates the gap by the session after it. Crypto's daily
moves enter as gaps, an overstatement too. A week's cost is the sum over markets of the market's
weight times its shortfall, on the side that hurts most for each market.

The total cap sizes the book that keeps the worst week of that sum within the same quarter of level
1's acceptance of the same week's ordinary loss.

### Rolls and splits

The engine's index adds each futures roll's gap, so it shows no roll jump. The public front-month
series do. `gstops/rolls.py` computes each roll from the genesis's rules, and `tests/test_rolls.py`
holds it to the roll times that the genesis lists for 2026 to 2028.

A closure of 3 hours or more, an overnight, weekend or holiday, is flagged when its reopening falls
in a roll's span. The span runs from the roll to 8 days on for an index, and 7 for a commodity. The
hourly series' flagged gaps are replaced by the nearest earlier unflagged gap of the same closure
kind, so the count and the tail of the rest stay.

`roll_flags.csv` lists each gap before and after. There are 114 closures: 12 in each of US500, US100
and US30, 8 in JP225, 14 in each of gold and silver, and 42 in WTI. Of those, 14 have a gap over 100
bps. The daily closes' flagged spans are dropped.

Yahoo's daily bars are split-adjusted. The shares' gap takes a split's ratio out where a bar is not
adjusted. A dividend is added back to the open, in the hourly bars too.

## Data and sources

The study reads these in place, without copying them:

- the [cap study](../cap-calibration/README.md)'s hourly bars, `data/derived/hourly_bars.npz`, 102
  weeks from 28 October 2024, and its market mix, `data/derived/market_mix.csv`;
- the [portfolio-margin study](../portfolio-margin/README.md)'s daily log closes for the 34 launch
  markets since 2016, `data/derived/daily_logclose.csv`, from FRED, Yahoo Finance and Binance;
- `config/production-genesis.toml`, for the launch markets, their margins, spreads, exposure caps,
  roll rules and stress levels.

The study adds two sources for the 20 US shares, committed as three files:

- `data/derived/share_days.npz`, four log returns a session from 2016 to 16 October 2026, and a flag
  on each earnings gap;
- `data/derived/earnings_gaps.csv`, each flagged release and its gap;
- `data/derived/ex_dividends.csv`, each ex-dividend date's dividend as a share of the previous
  close.

The raw pulls in `data/raw/` are gitignored. The two sources are these:

- **Daily open, high, low and close** from Yahoo Finance's chart endpoint, the one the cap study
  uses, from 2016 to 16 October 2026, with its dividend and split events. The study commits the log
  returns derived from them, not prices.
- **Earnings release dates** from the SEC's EDGAR submissions API (`data.sec.gov/submissions/`). The
  study takes each issuer's Form 8-K filings that carry Item 2.02 (Results of Operations and
  Financial Condition), with their acceptance times, from 2016. The fetch makes 2 requests per
  second.

The gap and trigger statistics rest on these numbers of observations, also in the CSV files:

| Estimate | Observations |
| --- | --- |
| Weekend gap, FX, indices, metals, WTI, hourly window | 102 per market |
| Overnight gaps, same markets | 1 to 31 per market |
| Weekend, long history (closure-spanning, daily closes) | 359 to 552 per market |
| Share overnight gaps, from 2016 | 2,623 to 2,711 per share |
| Share earnings gaps, from 2016 | 34 to 49 per share (89 TSLA, 1 XOM) |
| Stops, random entries, per market | 3,400 to 17,000 entries, a cell priced at 8 triggers or more |
| Stops, gap-timed, pooled per class | about 370 (commodities) to 54,000 (shares) entries |

## Limits

- **Two years of hourly bars.** Weekend gaps in FX, the indices and the metals come from 102
  weekends. The long history sets only a ratio. Its daily closes' return across a closure holds the
  session after it, so it overstates a gap. The tail beyond the 99th percentile is one or two
  events, and no tail model is fitted.
- **The gap-timed cost rests on pooled tails.** A class's closures are pooled in units of their own
  standard deviation, which assumes one tail shape. Beyond the data the last priced cost holds, a
  floor, since a cost does not fall with distance in these data.
- **How many stops are gap-timed is an assumption.** The proposal takes a quarter. A book in which
  every stop is timed to a gap needs minimum distances 6 to 8 times the proposed ones for EUR-USD,
  US500 and gold. The premium rises with them. The study measures no trader's behaviour.
- **The jump rule is an upper bound.** A step whose range is six times the median counts its whole
  excursion as one tick, which charges a fast, continuous move as a gap. It adds to the shortfall at
  wide distances more than at narrow ones. Gaps and jumps together are 1% to 19% of triggers at the
  distances shown above. The caps' worst gaps come from closures only, and leave out these
  excursions. Silver's largest hour range is 1,638 bps, against its worst gap of 603 bps.
- **The session overshoot is a model.** Crossings in the session cost a Brownian overshoot at 1
  second, scaled by the crypto grids' measured ratio, which is assumed for the other classes. No
  data below one hour exists for them.
- **The hourly bars, not the engine's index.** The bars are Yahoo's and Binance's, not the venues
  that the index uses. The cap study's cleaning zeros the gaps of holes of 3 to 24 hours in
  continuously traded futures and FX.
- **Replaced roll gaps.** A gap that a roll window touches is replaced by an earlier closure's gap
  of the same kind. That can drop a genuine gap and repeat a large one. WTI's 521 bps on 2025-06-22
  and JP225's 382 bps down on 2026-03-08 are in `roll_flags.csv` as replaced. The replacement
  removes the calendar spread only by luck, because the study does not estimate it.
- **Earnings release dates are EDGAR's acceptance times.** A company that files its 8-K after the
  release gets its gap on the wrong session. A company that files no Item 2.02 gets none. XOM has
  one, TSLA's 89 include filings that are not quarterly results, and AVGO's 34 start in 2018. The
  earnings columns and the earnings-timed premium rest on these dates.
- **Crypto has no gap.** Its jump hours and one-hour excursions stand in for gaps, and its worst
  hour, 11.4% (a log return) on 10 October 2025, sets BTC-USD's worst gap. The joint weeks over the
  long history use crypto's daily moves, an overstatement, and the hourly window's use its worst
  hour of each week.
- **The stop ends the position.** A 200:1 market closes out after a 0.25% loss, which is inside the
  indices' 50 bps minimum distance and the stops beyond it. The study assumes a position with a
  guaranteed stop is not closed out first, and does not size margin for it.
- **Hold.** A random entry is held up to five days, and the proposal depends on it, because it
  weights each mode by its trigger chance (`premium_hold.csv`).
- **A one-day hold.** With a one-day hold, 15 of 34 minimum distances move, most for the shares and
  WTI. AAPL moves from 150 to 750 bps, AMZN from 200 to 1,000, and WTI from 300 to 50. The 19 that
  stay have a premium 20% lower to 12% higher.
- **Longer holds.** With two days, 13 move, and the 21 that stay are 7% lower to 28% higher. With
  ten days, 8 move, and the 26 that stay are 14% lower to 20% higher.
- **Costs left out.** The study counts no financing on the position, no profit fee, and no spread
  income on the opening fill. A stop that triggers pays the closing spread the house forgoes, at the
  first band.
- **MSFT rests on two gaps.** Its minimum distance, 750 bps, is the first at which its loaded
  premium falls within a third of the distance. At 150, 200, 300 and 500 bps the premium is 36%,
  35%, 40% and 39% of it. The study checked the inputs and found them right.
  - MSFT's three largest closure gaps in the window are earnings releases
    (`data/derived/earnings_gaps.csv`). They are +1,111 bps on 2026-07-30, +941 on 2025-05-01 and
    -909 on 2026-01-29, each a log return. The daily bars show the same three within 73 bps
    (`largest_gaps.csv`). EDGAR gives MSFT 43 releases on the right sessions.
  - MSFT's earnings window is noisier than its history. Its 8 releases average 649 bps against 393
    bps over all 43, 1.65 times. LLY, AVGO and ORCL are higher, at 1.95, 1.88 and 1.78
    (`earnings_window.csv`). The loading takes the tail ratio at no less than 1, and MSFT's is 0.88,
    so those gaps count in full.
  - Leaving either upward gap out of MSFT's hourly window gives a minimum distance of 175 bps and a
    premium of 53 to 56 bps. Leaving out all three gives 125 bps and 38 bps. The pooled gap-timed
    curves, built from the daily history, keep the gaps (`gap_sensitivity.csv`, `run.py events`).
  - MSFT's row is therefore a threshold effect of two events, not an input error, and the proposal
    keeps it.
  - MSFT's cap ratio of 0.52 follows from the distance, since `h` is the worst gap less 750 bps. A
    book at the cap loses a fifth of what ordinary positions at the exposure cap lose in the worst
    gap, as in every other market. That is 0.52 x 463 bps over 1,213 bps, where 1,213 bps is the
    worst gap as a simple return.
- **The slope is set by the worst priced distance.** One distance's loaded cost fixes the slope for
  the whole range, so a single noisy cell raises every wider stop's premium. AVGO's 3,276 milli, the
  largest, rests on 4 priced distances. MSFT and META's slope of 1 rests on 1 and 3 priced
  distances.
- **The maximum distance's rule is a choice.** The maximum distance follows the one-third rule, the
  same as the minimum's, which is a choice, not a result. Costs beyond the last priced distance are
  unstated. The pooled gap-timed cost holds its last value there, and a maximum is never set past
  it.
- **Stress widening is noisy.** It rests on the top 2% and 0.5% of hours and the three after each, a
  few hundred entries a market. The ratio multiplies a curve that the data price at few distances.
  Eleven market-levels have no priced stressed distance.
- **No test against the engine.** The simulator is not compared with `Engine::apply` fills, and the
  caps are not run through the house model of the cap study.

## Re-running

From a virtualenv with `requirements.txt` installed, using Python 3.12 or newer, run these commands
in this directory, under `nice`:

```shell
python -I run.py fetch    # the shares' daily bars and EDGAR filings (public sources; a few minutes)
python -I run.py derive   # data/derived/share_days.npz, earnings_gaps.csv and ex_dividends.csv
python -I run.py all      # gaps, stops, premium, hold, slope, stress, caps, events, proposal, report (about 40 seconds)
python -I -m pytest tests
```

The stages are `gaps`, `stops`, `premium`, `hold`, `slope`, `stress`, `caps`, `events`, `proposal`
and `report`, each deterministic, each reading the committed data and the earlier stages' results.
`gstops/sim.py` holds the simulator, `gstops/premium.py` the premium and the minimum distance,
`gstops/slope.py` the slope and the maximum distance, `gstops/caps.py` the caps and
`gstops/rolls.py` the futures rolls.

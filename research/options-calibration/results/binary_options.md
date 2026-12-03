# Binary options

A binary is a yes/no bet on where the index settles: one USDC if it is at or above the strike at expiry,
nothing otherwise. It is bought at a price between 0 and 1 that reads as a probability, and sold back at the
live price less the spread. The study sizes the bets for BTC-USD and ETH-USD at daily and weekly expiries,
with hourly ones analysed and deferred, on a fixed ladder of round strikes that the house lists for each
expiry, each expiry's grid offset from the others, settled European on the index. A bet is paid for in full up
front, the price for yes and one less the price for no, so the house's risk is the net payout of the bets it
holds. The values in [the binary proposal](#the-binary-proposal) are for the owner to confirm; nothing here is
applied.

- [The quote](#the-quote): [short-dated volatility](#short-dated-volatility), [jumps](#jumps),
  [bounds](#bounds-on-the-quote)
- [The settlement window](#the-settlement-window)
- [The strike ladder](#the-strike-ladder)
- [Spread, cut-off and payout caps](#spread-cut-off-and-payout-caps)
- [The offset grids](#the-offset-grids) and [hourly expiries](#hourly-expiries)
- [The binary proposal](#the-binary-proposal)

## The quote

### Short-dated volatility

The venue lists a daily series that expires at 08:00 UTC and none shorter, so the shortest implied volatility
the public data holds is the daily series' own in its last hours. Its ATM level is the median IV, weighted by
the square root of the trade size capped at 5, of the trades within one standard deviation of the forward, a
median and not a fit because the last hours hold two or three strikes. It is taken for each expiry and bucket
of hours to expiry, from the 884,000 BTC and 574,000 ETH trades on a daily series since 2023
(`results/short_levels.csv`). It is lower than the 30-day index in the quiet hours before 08:00 and close to
it across a day:

| Hours to expiry | BTC estimates | BTC ATM, median | BTC over the index | ETH estimates | ETH ATM, median | ETH over the index |
|---|---|---|---|---|---|---|
| 0.5 to 1 | 219 | 42.8 | 0.80 | 189 | 58.4 | 0.86 |
| 1 to 2 | 620 | 39.6 | 0.77 | 534 | 53.7 | 0.80 |
| 2 to 4 | 1,039 | 36.3 | 0.73 | 919 | 50.0 | 0.77 |
| 4 to 6 | 1,209 | 35.7 | 0.74 | 1,089 | 49.1 | 0.77 |
| 18 to 24 | 1,402 | 41.8 | 0.89 | 1,389 | 53.6 | 0.89 |

In those hours the smile is more curved than the weeklies': pooled over days, BTC's skew is -1.3 and its
curvature 4.0 in the last two hours (ETH -2.2 and 5.1), against -1.9 and 2.8 for BTC's weekly. The level is
noisy. Between estimates an hour apart it moves 3.1 points at the median and 25 at the 99th percentile (BTC;
3.7 and 31 for ETH), against 2.6 at the 99th percentile for the index, so a bound set on it would be loose.
Trades on the series near the money are more than 5 minutes apart in 9% of gaps for BTC (11% for ETH), and
more than 30 minutes apart in 0.5% for BTC (0.8% for ETH) (`results/short_gaps.csv`). A gap is the time between
consecutive near-the-money trades of one expiry in its last six hours, across the edges of the hour buckets; 95 gaps
for BTC and 59 for ETH span a bucket with trades and no level estimate, which cannot say which of its trades were
near the money, and are left out.

The house should not quote a binary from that level. A binary's price is the probability that the move exceeds
a strike, and the index's moves have a narrower core than their variance suggests. Scale a move by the 30-day
index times a ratio that makes the median move a normal's, and call that the core. A move beyond one core
deviation is then more frequent than a normal's, and one beyond two many times more so:

| | Core over the index | Series level over the index | Core over the series level | Beyond 1, normal | Beyond 1, history | Beyond 2, normal | Beyond 2, history |
|---|---|---|---|---|---|---|---|
| BTC hourly | 0.584 | 0.749 | 0.63 | 0.159 | 0.171 | 0.023 | 0.059 |
| BTC daily | 0.663 | 0.887 | 0.75 | 0.159 | 0.176 | 0.023 | 0.059 |
| BTC weekly | 0.725 | 0.915 | 0.79 | 0.159 | 0.171 | 0.023 | 0.055 |
| ETH hourly | 0.623 | 0.792 | 0.62 | 0.159 | 0.173 | 0.023 | 0.060 |
| ETH daily | 0.726 | 0.892 | 0.81 | 0.159 | 0.177 | 0.023 | 0.056 |
| ETH weekly | 0.801 | 0.931 | 0.86 | 0.159 | 0.171 | 0.023 | 0.051 |

The hourly core is the root mean square of its 24 hourly ratios, and its third column compares the hours of
the series' level, 02:00 to 07:00 UTC, where the core is 0.48 of the index for BTC and 0.51 for ETH. A normal
on the series' level is 16% to 62% wider than the core. It prices a strike one core deviation above the index
at 0.26 for BTC's hourly bet, against 0.171 in history.

The proposal quotes the core, and quotes it for what a bet has left. Each ratio belongs to a horizon, because
the tails thin as moves are summed and the ratio grows with it. The ratio of a bet is the hourly one at an
hour of life, the daily at a day and the weekly at a week, joined by straight lines in the log of the life, so
that a quote never steps as the life runs out. The hours it has left set a factor on it, the root mean square
of the UTC hour factors over those hours over their value for a day. An hourly bet is quoted at its own hour's
factor, which runs from 0.76 at 04:00 UTC to 1.46 at 14:00 for BTC (0.75 and 1.47 for ETH), Asian midday and
the European and American night to the US open. A daily or weekly bet always ends in the hour from 07:00 to
08:00, whose factor is 0.84 for BTC and 0.85 for ETH. The ratio of the core to the index by hour runs from
0.45 to 0.85 for BTC and 0.47 to 0.92 for ETH (`results/hour_profile.csv`).

The series' level carries more about the next hours than the index does. On the 3,254 BTC and ETH estimates
that have an 08:00 settlement behind them, forecast from the last trade of their bucket, its log likelihood is
higher by 0.14 to 0.81 nats an estimate, by two standard errors or more in 6 of the 8 buckets
(`results/quote_base.csv`). It exists only for the last six hours before 08:00, so the proposal keeps the
index as the quote's one always-present input and leaves the series' level as a refinement the feature may
add, whose tails would need their own table.

The smile's slope matters less than it looks. A binary is minus the call's slope in strike, so on the pooled
smile, scaled to the core, a yes half a deviation below the index is worth 4 cents more than on a flat one and
half a deviation above it 2 cents less. History sits at the flat price: 0.691 flat, 0.732 on the smile and
0.701 in history below the index, and 0.309, 0.286 and 0.308 above it (BTC, hourly;
`results/smile_slope.csv`). The proposal prices on a flat smile and lets the tail floors carry what the wings
would.

### Jumps

The tails are not a normal's. Beyond three deviations of the core a normal has 0.13% of moves on a side, and
history has 2.0% to 2.6% on BTC at every horizon. Beyond four it has 0.8% to 1.3% where a normal has none. The
quote that makes the median move a normal's makes the 99th percentile of the move 1.6 to 2.1 times, and the
99.9th 1.7 to 3.2 times, a normal's. Shares differ little between horizons, markets and sides
(`results/jump_tails.csv`):

| Beyond k, BTC | 1 | 1.5 | 2 | 2.5 | 3 | 3.5 | 4 |
|---|---|---|---|---|---|---|---|
| A normal, one side | 0.159 | 0.067 | 0.023 | 0.0062 | 0.0013 | 0.00023 | 0.00003 |
| Hourly, up / down | 0.174 / 0.169 | 0.099 / 0.098 | 0.059 / 0.060 | 0.037 / 0.039 | 0.024 / 0.026 | 0.017 / 0.018 | 0.011 / 0.013 |
| Daily, up / down | 0.177 / 0.176 | 0.102 / 0.101 | 0.059 / 0.059 | 0.036 / 0.033 | 0.021 / 0.020 | 0.012 / 0.013 | 0.008 / 0.009 |
| Weekly, up / down | 0.177 / 0.166 | 0.099 / 0.090 | 0.060 / 0.051 | 0.037 / 0.032 | 0.021 / 0.022 | 0.014 / 0.014 | 0.009 / 0.009 |

The shares move with the year (`results/jump_tails_by_year.csv`). Beyond two deviations on BTC's hourly moves
they were 4.2% to 4.7% in 2023 and 7.2% to 7.5% in 2026, and beyond one deviation 13% to 14% in 2023 and 19%
to 20% in 2026. The table is the five-year average, and a parameter to re-estimate on live fills.

A normal prices a strike three deviations out at 0.13 cents, and a client would buy yes at that price for a 2%
chance. The proposal floors every price at the share of history that moved that far, side by side and horizon
by horizon. The yes price of a strike above the index is at least the up share at its distance, and the yes
price of a strike below it at most one less the down share. A floor starts at one deviation and holds at its
first value inside it, so that a price never rises with the strike. A bet's floors are those of the three
horizons' tables weighted by the log of its life left, as its ratio is (`tail_floors`). Inside about 0.93
deviations a normal on the core stands. It is within 2.1 cents of history on either side there. The base
spread (below) covers the gap the two sides share. The one-sided part that the sample's drift adds, up to 1.3
cents on a side, is not priced. The hourly tails rest on 48,263 windows, the daily on 2,010 independent days
and the weekly on 286 weeks, so the weekly floors at three deviations rest on 6 events.

### Bounds on the quote

The quote is the index times a ratio, so its bounds are on the quoted level, as the smile's are on its ATM
level. They are its floor and ceiling over the history of every multiple a bet can be quoted at (an hourly
bet's ratio at each hour's factor, which sets the extremes, and a daily or weekly bet's, which lies between
them); its step a minute and an hour, which is the index's times the largest multiple (0.85 for BTC and 0.92
for ETH); and the age past which a quote's price may be a cent wrong from a level that has since moved. A
price moves by at most 0.242 of the level's relative change, at a strike one deviation out, so a cent is a
relative drift of the level of 4.1%. `results/binary_hits.csv` counts how often history broke each:

| Bound | BTC | ETH | History against it |
|---|---|---|---|
| Level floor | 10 points | 10 points | no hits in 297,018 quoted levels each |
| Level ceiling | 175 points | 225 points | no hits |
| Step per minute | 0.75 points | 0.75 points | 4 of 267,312 minutes (BTC), 17 of 267,316 (ETH) |
| Step per hour | 6.5 points | 7.5 points | 48 of 49,501 hours (BTC), 41 of 49,501 (ETH) |
| Staleness | 10 minutes | 15 minutes | 208 of 267,157 windows (BTC), 147 of 267,090 (ETH) |

The floor is the lowest multiple of 5 under the lowest quoted level, and the ceiling the next multiple of 25
over 1.1 times the highest, as the options' are. The steps are the index's 99.99th percentile a minute and
99.9th an hour, and the age is the longest tried at which the 99.9th percentile of the drift stays within the
limit. A real spike moves the level past a step, and the quote follows it a step at a time.

## The settlement window

The options settle on a 30-minute average, which for an hourly bet is half of its life. An average over the
last `w` of a life `T` has the variance of a move over `T - 2w/3`, and its answer differs from the last
print's. Over 17,135 hourly expiries of BTC, with strikes spread across plus and minus one deviation of the
half-life's move, a 5-minute average changes the answer of 3.1% of bets, a 10-minute one 4.8% and a 30-minute
one 9.5%. Daily bets at 30 minutes change for 1.9% and weekly bets for 0.8% (`results/window_flip.csv`). The
average lags the last print by 0.07% of the index at the median and 0.67% at the 99th percentile at 30 minutes
for hourly bets, and by 0.21% at the 99th at 5 (`results/window_gap.csv`).

A longer window buys protection from a bad price and from a push. The index is the mean of two venues and the
engine gives no price when they differ by more than 25 bps, so one source wrong for a minute by the most it
may be moves the index by 12.5 bps for that minute and the average by 12.5 bps divided by the window's
minutes. Against that hourly rung, a one-minute window lets that cross 1.05 of a rung, and five minutes hold
it to 0.21.

The rung spacing that protection is set on is the tightest the ladder lists at any level from the 10th percentile
up, as it is rounded: 12.0 bps for an hourly BTC bet, where the median level's would be 12.0 bps. In nine hours
of ten the ladder is no tighter at today's price. Steps round to the nearest in the log, so a weekly step, held
to a multiple of the daily step, can fall as the daily step grows: re-derived at BTC $35,000, the 10th percentile
level lists $200 dailies and a $600 weekly step, and a level 3% above it $250 and $500, so the weekly figures are
taken at the smallest step over the levels (each weekly ceiling's net of daily strikes at the pair that has that
step). At today's price no level lists a weekly step below the 10th percentile level's. The rounded step changes with the price, and a rung that is tighter in basis
points lets a bad quote move the average further and a push cost less. So the window holds only while the
index stays between $72,049 and $99,638 for BTC hourly bets ($2,328 and $4,634 for ETH), the prices at which
the step and the quarter-rung rule hold, and the payout ceilings are priced at the tightest rung the band
allows (its top), so they hold across it and are lower than a push costs anywhere else in it. Both are derived
again when the price leaves that band (`spot_band_low_usd` and `spot_band_high_usd` in
`results/binary_rules.json`, for every expiry by the same rule): `run.py ladder --spot BTC=<price> --spot
ETH=<price>`, then `binrules` and `binproposal`, as the README's re-running section gives. The quote, the
tails and the house's caps do not depend on the price.

A refresh takes effect from the next weekly's listing: the week's dailies keep the step they were listed with,
whose window and ceilings hold only inside its band, until then.

A push is a trader moving the venues' prices. Its cost is the sweep of the books to the depth that moves the
index, measured on the public order books of both venues (`results/book_depth.csv`, 8 snapshots of each
market's two books, 15:34 to 17:20 UTC on 2 December 2026; the thinnest snapshot is used):

| Depth | BTC Coinbase, notional | BTC Coinbase, sweep cost | BTC Kraken, notional | BTC Kraken, sweep cost |
|---|---|---|---|---|
| 5 bps | $0.2M | $161 | $0.1M | $100 |
| 10 bps | $1.0M | $1,253 | $2.0M | $2,870 |
| 20 bps | $1.9M | $3,906 | $4.1M | $7,496 |
| 50 bps | $4.0M | $17,507 | $7.2M | $28,269 |

A sweep's cost is its slippage against the mid on the way in and again on the way out. To flip the strike
beside the settlement, a push must move it by some part of a rung. The study takes a quarter, 2.5 bps of the
index for an hourly BTC bet, and moves either both venues by that or one venue by twice that, the second only
while the engine's 25 bps limit lets the venues differ by it. The cheapest costs $2. Holding the book there
through the window costs at least that once for each minute, the books refilling at least that often. The most
a strike may pay is that cost times the window's minutes, to two figures: $11 for an hourly BTC bet, which is
why hourly bets are deferred, and the `max_strike_payout_usdc` of the proposal for a daily one (a weekly one
is net of the daily strikes its push reaches). It is the cost of that push and not a bound on every attack. An
attacker who sees the average near a strike needs less, and the ceiling falls steeply with the reach (USDC):

| Reach of a push, of a rung | 1/16 | 1/8 | 1/4 | 1/2 |
|---|---|---|---|---|
| BTC hourly | $0 | $0 | $11 | $1,700 |
| ETH hourly | $0 | $10 | $110 | $1,500 |
| BTC daily | $780 | $11,000 | $130,000 | $380,000 |
| ETH daily | $6,000 | $32,000 | $130,000 | $400,000 |
| BTC weekly | $110,000 | $340,000 | $1,000,000 | $2,400,000 |
| ETH weekly | $76,000 | $250,000 | $670,000 | $2,200,000 |

A longer window multiplies the ceiling and divides the bad quote's move, and costs variance and answers (BTC,
hourly):

| Window | Answers changed | Bad quote, in rungs | Variance kept | Strike ceiling |
|---|---|---|---|---|
| 1 minute | 0.0% | 1.05 | 99% | $2 |
| 2 minutes | 1.4% | 0.52 | 98% | $4 |
| 5 minutes | 3.1% | 0.21 | 94% | $11 |
| 10 minutes | 4.8% | 0.10 | 89% | $22 |
| 15 minutes | 6.4% | 0.07 | 83% | $34 |
| 30 minutes | 9.5% | 0.03 | 67% | $68 |

The proposal takes the shortest window under which a bad quote moves the average by at most a quarter of a
rung: the options' 30 minutes for the daily and weekly bets (an hourly bet would need 5 minutes, in both
markets). Their answers change for 1.9% and 0.8% of bets (BTC), as the options' do, and their rungs are wide
enough that the same bad quote moves them 0.007 of one. The average of an hourly bet would start 5 minutes
before expiry, so the quote at the cut-off still prices the whole of it.

## The strike ladder

A rung is `alpha` standard deviations of the bet's life, in the quote's own deviation. The ladder holds rungs
out to `H` deviations either side of the index, as round numbers: the strike step is the one of 1, 2, 2.5 and
5 times a power of ten nearest `alpha` times a deviation at listing, in dollars. At `alpha` 0.5 adjacent yes
prices at the money differ by 15 to 22 cents at the median level, which a trader reads as a change of odds. At
0.25 they differ by 8 to 13 and the ladder holds twice the markets, and at 0.75 by 21 to 37
(`results/ladder.csv`). The length covers 2.5 deviations either side. History settles outside a ladder that
long at most 4% to 7.2% of the time (the tails above, taken at the ladder's nearer end on both sides, so a
bound), and a yes price at an end rung is floored at 2.5 deviations at 3% to 4%; the rounded ladders reach
beyond that, to 1.4% to 2.8% at the median level.

| BTC at the minute data's last price, $83,678 | Hourly | Daily | Weekly |
|---|---|---|---|
| A deviation of the quote at the median level | 26.5 bps | 150 bps | 435 bps |
| Strike step at the 10th, 50th and 90th percentile of the quoted level | $100, $100, $200 | $500, $500, $1,000 | $2,000, $2,000, $3,000 |
| Rungs, same levels | 13, 15, 11 | 15, 17, 13 | 11, 13, 13 |
| Yes price step at the money | 0.18 | 0.16 | 0.22 |
| Settles outside the ladder, at most | 6.4% | 5.4% | 6.4% |
| Series listed a year, one market | 131,400 | 6,205 | 676 |

ETH's steps at $2,534 are $5, $25 and $100 at the median level, and its rungs at the three levels are hourly
11, 15, 19; daily 15, 17, 11; weekly 11, 15, 15. The count of series is the cost of the ladder. Markets are
never removed from the engine's state, and an hourly bet would list 24 ladders a day: 131,400 series a year
for each of the two markets (a daily bet lists 6,205). At `alpha` 0.75 the hourly ladder is 9 rungs and 78,840
series, with yes prices 35 cents apart.

## Spread, cut-off and payout caps

**Spread.** The quote has two parts, a base spread and a lag term. A spread is a width: a client pays half of
it above the mid on the way in, and sells back at half of it below. The base of a kind is the largest, over
the tables of the lives it passes through (a weekly bet's include the daily's and the hourly's), of twice the
largest gap between a normal's price and the share of history beyond a strike inside one deviation, taking the
mean of the two sides so that the sample's drift is not priced. It is 3.5 cents for a daily bet and 3.5 for a
weekly for BTC, and 3.5 and 3.5 for ETH. The lag term is what a client could win by acting on a move of the
index the quote has not yet priced, which is the largest change of the whole quote, floors included, for the
market's markout spread of index move either way (1.68 bps for BTC and 2.53 for ETH, the launch genesis's
measure of the lag a fill can carry), and the width is twice it, so that the half the client pays covers it. A
binary near expiry is very sensitive. At 15 minutes to an hourly expiry, with the quoted level at its median,
a basis point at the money moves the price 3.4 cents, so the lag term is the larger part of the spread there.

**Cut-off.** After it no new bet is taken. It is the shortest time before expiry at which the lag term at the
money is within 10 cents wide at the median quoted level of the kind, and no shorter than the window. A daily
or weekly bet ends in the hour from 07:00 to 08:00, so its level is that hour's, and a bet with so little life
left is quoted at the hourly ratio. The width in cents, by minutes to expiry (`results/binary_cutoff.csv`):

| Level (points), minutes to expiry | 10 | 15 | 20 | 30 | 45 | 60 |
|---|---|---|---|---|---|---|
| BTC hourly, 5-minute window, at the 10th percentile level (18.5) | 20.3 | 15.4 | 12.9 | 10.2 | 8.2 | 7.0 |
| BTC hourly, at the median level (24.8) | 15.2 | 11.5 | 9.6 | 7.6 | 6.1 | 5.2 |
| BTC hourly, at the 90th percentile level (34.7) | 10.8 | 8.2 | 6.8 | 5.4 | 4.3 | 3.7 |
| ETH hourly, at the median level (38.1) | 14.9 | 11.2 | 9.4 | 7.4 | 6.0 | 5.1 |
| BTC daily, 30-minute window, at the median level of its last hour (21.3) |  |  |  | 14.4 | 9.1 | 7.2 |
| ETH daily, at the median level of its last hour (35.3) |  |  |  | 13.1 | 8.3 | 6.6 |
| BTC weekly, at the median level of its last hour (21.3) |  |  |  | 14.4 | 9.1 | 7.2 |

An hourly bet would be open for its first 40 minutes, and a daily or weekly bet closes 45 minutes before its
expiry. In the quietest tenth of hours the spread at the cut-off is wider (12.9 cents for an hourly BTC bet),
so the quote also refuses a bet whose spread would be over 20 cents. That guard is not reached at these
cut-offs in history's quiet hours, and a collapse in volatility would reach it (`results/binary_refusal.csv`).
Selling a bet back stays open until the window starts. It is a trade against the same quote, and against the
same caps where it adds to the house's net payout. The limit on a spread applies to a new bet here; whether a
sell-back is also refused once the spread passes it is for the owner to decide, and until then a sell-back
near the window is filled at the quote with that width. The study's days hold every bet to the window's end.

**Caps.** The study asks what clients could build under the caps and what the house would lose on its worst
day, with both markets on the same days. A day is a 24-hour window of the index's history, drawn from 48,000
hourly windows. Its loss is the change in the house's net worth over it: each bet it has sold is worth to it
the price paid less the bet's value now, which is its payout once settled and its mid price while open. The
series that matter are the daily bet that settles in the window and the next, and the weekly bet open at its
start and, on a Friday, the next. Hourly bets are not in it: they are deferred. Each series is filled by a
Poisson flow, scaled to the largest size at which no fill, taken in time order, leaves it past a cap, with no
hedging and no sell-backs. A bet is bought at the quote's price at its time (the core, the floors and the
spread), and a series that settles does so on the average of its window, from one noise shared by every series
that ends at that hour. The flow takes yes or no on a day-wide lean, with a habit of buying the cheaper side,
and favours near strikes. Two caps bound a series: the per-expiry cap, the most the house can lose over all of
an expiry's strikes whichever way it settles, and the per-strike cap, the most a single strike's net payout
can be. Each market's and kind's standalone loss gets an equal share of the budget, and the caps scale
together until the day's loss of both markets at the 99.9th percentile is 5% of NAV, the options' budget for
one market (`results/binary_ratio.csv`):

- The per-expiry cap does the work. A tighter per-strike cap only throttles volume at the same risk, so the
  proposal sets the tightest one that binds in at most 10% of series, 1.33 times the per-expiry cap. It binds
  in 2% of series at most, and keeps 99.8% of the volume that a per-strike cap sixteen times the expiry's
  allows.
- The caps move with the flow (`results/binary_cases.csv`). Across the eight flows tried the per-expiry cap is
  1.15% to 1.54% of NAV for BTC's daily bets and 1.69% to 2.41% for its weekly ones. The proposal takes the
  lowest, so that the day's loss at the 99.9th percentile is within 5% under each flow: 3.6% to 5.0%
  (`results/binary_flows.csv`).
- A budget of 2.5% halves every cap, and one of 10% doubles them. The budget is the binaries' own: the
  options' loss comes on top of it.

The day's loss of both markets at the proposed caps and the base flow: a profit of 0.3% at the median, then
1.1% at the 90th percentile, 2.8% at the 99th, 4.1% at the 99.9th and 5.1% at the 99.99th of NAV. BTC alone
loses 2.6% at the 99.9th, ETH alone 2.5%. Spread income if every series filled to its cap each day would be
about 0.33% of NAV a day, under the flow assumed here, with no sell-backs, and not an estimate of revenue. The
simulated flow is uninformed. Against clients who bought the side that wins, the caps bound each series' loss
from the premiums collected over its life, at most 11.2% of NAV over the series a window can hold. They do not
bound a day's loss, which also takes the marks at its start: a bet bought before the window at 0.90 and marked
at 0.50 when it starts loses 0.50 in the window if it pays, five times the 0.10 of cap it used.

The payout ceilings of [the window](#the-settlement-window) are in dollars. A strike of a daily BTC bet may
pay at most $130,000, which is under 1.52% of NAV for any NAV above $8.5M. A weekly strike's is $740,000: the
ceiling its own push would allow, $1,000,000, less the 2 daily strikes the same push still reaches (see [the
offset grids](#the-offset-grids)).

### The offset grids

Every expiry has a grid of its own, offset so that a daily push reaches no weekly strike. The weekly step is a
whole multiple of the daily step ($2,000 weekly and $500 daily for BTC at the median level; the ladder stage
rounds it to one), so with both grids on round numbers every weekly strike is also a daily one, and a daily
push that flips it flips both and pays both ceilings. The weekly grid is shifted by half a daily rung, so
every weekly strike lies half a daily rung from the nearest daily one, and a daily push, a quarter of a daily
rung, reaches none. A weekly push, a quarter of a weekly rung, still sweeps up to 2 daily strikes around the
weekly strike it flips, shifted or not, so the weekly ceiling is the cost of its push less those daily
ceilings: everything one push flips pays no more than the push costs. A weekly step is the whole number of
daily steps nearest the round number its own rule gives, in log distance as the round steps are measured and a
tie taking the larger, and the days of a week keep the daily step the weekly was listed with, whatever their
own level, so the shift holds all week. A held step wider than a day's own only widens its rungs; one
narrower, because the index has risen past the step's band mid-week, narrows them below what the daily ceiling
was priced on, so the daily ceilings hold only while the index stays inside the held step's band for the week
(`spot_band_low_usd` and `spot_band_high_usd`), and a refresh takes effect for the next weekly's listing, not
for the week in force. The stage nets the weekly ceiling as if the grids coincide for steps given by hand that
are not whole multiples. The shift is `strike_offset_of_daily_rung_bps` in the proposal. The house's simulated
day lists its strikes on these grids (`opts/binhouse.py`).

### Hourly expiries

Hourly bets are not proposed. Their ceiling per strike is $11 for BTC and $110 for ETH at a 5-minute window: a
rung of a few basis points is cheap to move against the depth of the two venues' books, and the shortest
window that keeps a bad quote inside a quarter of a rung is 5 minutes. A strike that pays so little is not a
product, and a longer window costs variance and answers (the table above). The analysis stays here as the
reason, and the stages still compute the hourly rules (`results/binary_rules.json`); listing them needs a
settlement source that is harder to move than two venues' books.

## The binary proposal

`results/binary_proposal.toml`, for the owner to confirm; the section and key names are a proposal. BTC's
section, abridged:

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
max_strike_payout_tenth_bps = 1524
max_expiry_payout_tenth_bps = 1143
strike_offset_of_daily_rung_bps = 0
max_strike_payout_usdc = "130000"
# ... the daily and weekly expiries, and ETH-USD's section, in the same form
```

| | BTC daily | BTC weekly | ETH daily | ETH weekly |
|---|---|---|---|---|
| Settlement window | 30 minutes | 30 minutes | 30 minutes | 30 minutes |
| Cut-off | 45 minutes | 45 minutes | 45 minutes | 45 minutes |
| Base spread | 3.5 cents | 3.5 cents | 3.5 cents | 3.5 cents |
| Per-expiry cap, share of NAV | 1.15% | 1.69% | 1.14% | 1.60% |
| Per-strike cap, share of NAV | 1.54% | 2.26% | 1.53% | 2.14% |
| Per-strike ceiling | $130,000 | $740,000 | $130,000 | $410,000 |

The proposal fixes choices that the data does not: the rung spacing of half a deviation and the ladder length
of 2.5, the start of the floors at one deviation, the share of series (a tenth) a strike cap may bind in, the
window at most a sixth of a bet's life, and the loss budget (5% of NAV at the 99.9th percentile over a day,
for both markets together) and its equal split among the markets and kinds of expiry; the reach of a push (a
quarter of a rung) and the length of a bad quote (a minute); the 10 cents of spread the lag term may ask at
the money at the cut-off and the 20 past which a bet is refused; the books' refill (once a minute); the index,
not the series' level, as the quote's base; and the lag a price may carry, which is the markout spread of a
CFD fill.

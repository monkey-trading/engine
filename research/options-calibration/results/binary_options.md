# Binary options

A binary is a yes/no bet on where the index settles: one USDC if it is at or above the strike at expiry, nothing
otherwise, bought at a price between 0 and 1 that reads as a probability and sold back at the live price less the
spread. The study sizes them for BTC-USD and ETH-USD at hourly, daily and weekly expiries, on a fixed ladder of round strikes the
house lists for each expiry, settled European on the index. A bet is paid for in full up front (the price for yes, one less the
price for no), so the house's risk is the net payout of the bets it holds. The values in
[the binary proposal](#the-binary-proposal) are for the owner to confirm; nothing here is applied.

- [The quote](#the-quote): [short-dated volatility](#short-dated-volatility), [jumps](#jumps),
  [bounds](#bounds-on-the-quote)
- [The settlement window](#the-settlement-window)
- [The strike ladder](#the-strike-ladder)
- [Spread, cut-off and payout caps](#spread-cut-off-and-payout-caps)
- [The binary proposal](#the-binary-proposal)

## The quote

### Short-dated volatility

The venue lists a daily series that expires at 08:00 UTC and none shorter, so the shortest implied volatility the public data
holds is the daily series' own in its last hours. Its ATM level is the size-weighted median IV of the trades within one standard
deviation of the forward (a median, not a fit: the last hours hold two or three strikes), taken for each expiry and bucket of hours
to expiry from the 884,000 BTC and 574,000 ETH trades on a daily series since 2023 (`results/short_levels.csv`). It is lower than the
30-day index in the quiet hours before 08:00 and close to it across a day:

| Hours to expiry | BTC estimates | BTC ATM, median | BTC over the index | ETH estimates | ETH ATM, median | ETH over the index |
|---|---|---|---|---|---|---|
| 0.5 to 1 | 219 | 42.8 | 0.80 | 189 | 58.4 | 0.86 |
| 1 to 2 | 620 | 39.6 | 0.77 | 534 | 53.7 | 0.80 |
| 2 to 4 | 1,039 | 36.3 | 0.73 | 919 | 50.0 | 0.77 |
| 4 to 6 | 1,209 | 35.7 | 0.74 | 1,089 | 49.1 | 0.77 |
| 18 to 24 | 1,402 | 41.8 | 0.89 | 1,389 | 53.6 | 0.89 |

In those hours the smile is more curved than the weeklies': pooled over days, BTC's skew is -1.3 and its curvature 4.0 in the last two
hours (ETH -2.2 and 5.1), against -1.9 and 2.8 for BTC's weekly. The level is noisy: between estimates an hour apart it moves 3.1
points at the median and 25 at the 99th percentile (BTC; 3.7 and 31 for ETH), against 2.6 at the 99th percentile for the index,
and a bound set on it would be loose. Trades on the series near the money are more than 5 minutes apart in 8% of gaps for BTC (10% for
ETH) and more than 30 minutes in 0.4% (`results/short_gaps.csv`).

The house should not quote a binary from that level. A binary's price is the probability that the move exceeds a strike, and the
index's moves have a narrower core than their variance suggests. Scaled by the 30-day index times a ratio that makes the median
move a normal's (the core), 17% to 18% of moves are beyond one deviation on a side against a normal's 16%, and 5% to 6% beyond two against 2.3%:

| | Core over the index | Series level over the index | Core over the series level | Beyond +1, normal | Beyond +1, history | Beyond +2, normal | Beyond +2, history |
|---|---|---|---|---|---|---|---|
| BTC hourly | 0.575 | 0.749 | 0.63 | 0.159 | 0.174 | 0.023 | 0.059 |
| BTC daily | 0.663 | 0.887 | 0.75 | 0.159 | 0.177 | 0.023 | 0.059 |
| BTC weekly | 0.725 | 0.915 | 0.79 | 0.159 | 0.177 | 0.023 | 0.060 |
| ETH hourly | 0.613 | 0.792 | 0.62 | 0.159 | 0.175 | 0.023 | 0.059 |
| ETH daily | 0.726 | 0.892 | 0.81 | 0.159 | 0.178 | 0.023 | 0.055 |
| ETH weekly | 0.801 | 0.931 | 0.86 | 0.159 | 0.175 | 0.023 | 0.051 |

A normal on the series' level is 16% to 61% wider than the core, and prices a strike one core deviation above the index at 0.26 for
BTC's hourly bet (0.159 is a normal on the core) against 0.174 in history. The proposal quotes the core: the index times the ratio in
the first column, and for an hourly bet the ratio of the UTC hour the bet is struck in. That ratio runs from 0.77 of its mean at 04:00
UTC to 1.48 at 14:00 for BTC (0.76 and 1.50 for ETH), a quiet Asian night to the US open (`results/hour_profile.csv`). The series' level does
carry more about the next hours than the index does: on the 1,600 daily-series estimates that have an 08:00 settlement behind them its log
likelihood is higher by 0.07 to 0.75 nats an estimate, by more than two standard errors in six of the eight buckets
(`results/quote_base.csv`). It exists only for the last six hours before 08:00, so the proposal keeps the index as the quote's one
always-present input and leaves the series' level as a refinement the feature may add, whose tails would need their own table.

The smile's slope matters less than it looks. A binary is minus the call's slope in strike, so on the pooled smile (scaled to the core) a
yes half a deviation below the index is worth 4 cents more than on a flat one and half a deviation above it 2 cents less, but history
sits at the flat price: 0.691 flat, 0.731 on the smile and 0.701 in history below the index, and 0.308, 0.286 and 0.308 above it (BTC,
hourly; `results/smile_slope.csv`). The proposal prices on a flat smile and lets the tail floors carry what the wings would.

### Jumps

The tails are not a normal's. Beyond three deviations of the core a normal has 0.13% of moves on a side; history has 2.0% to 2.6% on BTC at every
horizon, and 0.8% to 1.3% beyond four, where a normal has none. The quote that makes the median move a normal's makes the 99th percentile
of the move 1.6 to 2.1 times, and the 99.9th 1.7 to 3.2 times, a normal's. Shares differ little between horizons, markets and sides
(`results/jump_tails.csv`):

| Beyond k, BTC | 1 | 1.5 | 2 | 2.5 | 3 | 3.5 | 4 |
|---|---|---|---|---|---|---|---|
| A normal, one side | 0.159 | 0.067 | 0.023 | 0.0062 | 0.0013 | 0.0002 | 0.00003 |
| Hourly, up / down | 0.174 / 0.169 | 0.099 / 0.098 | 0.059 / 0.060 | 0.037 / 0.039 | 0.024 / 0.026 | 0.017 / 0.018 | 0.011 / 0.013 |
| Daily, up / down | 0.177 / 0.176 | 0.102 / 0.101 | 0.059 / 0.059 | 0.036 / 0.033 | 0.021 / 0.020 | 0.012 / 0.013 | 0.008 / 0.009 |
| Weekly, up / down | 0.177 / 0.166 | 0.099 / 0.090 | 0.060 / 0.051 | 0.037 / 0.032 | 0.021 / 0.022 | 0.014 / 0.014 | 0.009 / 0.010 |

The shares move with the year (`results/jump_tails_by_year.csv`): beyond two deviations on BTC's hourly moves they were 4.2% to 4.7% in 2023 and
7.2% to 7.4% in 2026, and beyond one deviation 13% to 14% in 2023 and 19% to 20% in 2026. The table is the five-year average and a parameter to
re-estimate on live fills.

A normal prices a strike three deviations out at 0.13 cents, and a client would buy yes at that price for a 2% chance. The
proposal floors every price at the share of history that moved that far, side by side and horizon by horizon: the yes price of a
strike above the index is at least the up share at its distance, and the yes price of a strike below it at most one less the down share,
from one deviation out (`tail_floors`; the horizon is the life left: up to two hours, up to two days, longer). Inside one deviation a
normal on the core stands: it is within 2.1 cents of history on either side, and the base spread (below) covers it. The hourly
tails rest on 48,000 windows, the daily on 2,000 independent days and the weekly on 286 weeks, so the weekly floors at three deviations
rest on six events.

### Bounds on the quote

The quote is the index times a ratio, so its bounds are on the quoted level, as the smile's are on its ATM level: its floor and ceiling
over the history of every kind, its step a minute and an hour (the index's, times the largest ratio: 0.85 for BTC and 0.92 for ETH),
and the age past which a quote's price may be a cent wrong from a level that has since moved (1.67 vol points: the price change of a
rung at one deviation, 0.6 cents a point at a level of 40). `results/binary_hits.csv` counts how often history broke each:

| Bound | BTC | ETH | History against it |
|---|---|---|---|
| Level floor | 10 points | 10 points | no hits in 148,500 hours each |
| Level ceiling | 175 points | 225 points | no hits |
| Step per minute | 0.75 points | 0.75 points | 4 of 267,000 minutes (BTC), 17 (ETH) |
| Step per hour | 6.5 points | 7.5 points | 48 of 49,500 hours (BTC), 41 (ETH) |
| Staleness | 5 minutes | 10 minutes | 47 of 267,000 five-minute windows (BTC), 189 of ten-minute windows (ETH) |

The floor is the lowest multiple of 5 under the lowest quoted level, and the ceiling the next multiple of 25 over 1.1 times the highest,
as the options' are. The steps are the index's 99.99th percentile a minute and 99.9th an hour: a real spike moves the level past them and
the quote follows a step at a time.

## The settlement window

The options settle on a 30-minute average, which for an hourly bet is half of its life. An average over the last `w` of a life
`T` has the variance of a move over `T - 2w/3`, and its answer differs from the last print's: over 17,135 hourly expiries of BTC,
with strikes spread across plus and minus one deviation of the half-life's move, a 5-minute average changes the answer of 3.1% of
bets, a 10-minute 5.0% and a 30-minute 9.7% (daily bets at 30 minutes, 1.9%; weekly, 1.2%; `results/window_flip.csv`). The average lags the
last print by 0.07% of the index at the median and 0.67% at the 99th percentile at 30 minutes for hourly bets, and by 0.21% at the 99th
at 5 (`results/window_gap.csv`).

A longer window buys protection from a bad price and from a push. The index is the mean of two venues and the engine gives no price when
they differ by more than 25 bps, so one source wrong for a minute by the most it may be moves the index by 12.5 bps for that minute and
the average by 12.5 bps divided by the window's minutes. Against an hourly rung's 13 bps, a one-minute window lets that cross 0.94 of a rung; five
minutes hold it to 0.19. The push is a trader moving the venues' prices: the cost of sweeping the books, to a quarter of a rung
(the most it must reach to flip the strike beside it), is measured on the public order books of both venues (`results/book_depth.csv`,
8 snapshots of each market's two books, 15:34 to 17:20 UTC on 02.12.2026; the thinnest snapshot is used):

| Depth | BTC Coinbase, notional | BTC Coinbase, sweep cost | BTC Kraken, notional | BTC Kraken, sweep cost |
|---|---|---|---|---|
| 5 bps | $0.2M | $161 | $0.1M | $100 |
| 10 bps | $1.0M | $1,253 | $2.0M | $2,870 |
| 20 bps | $1.9M | $3,906 | $4.1M | $7,496 |
| 50 bps | $4.0M | $17,507 | $7.2M | $28,269 |

A sweep's cost is its slippage against the mid on the way in and again on the way out. The cheapest push on BTC to a quarter of an hourly
rung (3.3 bps of the index) costs $116. Holding the book there through the window costs at least that once for each minute, the
books refilling at least that often, so the strike an attacker can win must not pay more than the cost times the window's minutes:
$500 for an hourly BTC bet. That is the `max_strike_payout_usdc` of the proposal. A longer window multiplies it and
divides the bad quote's move, and costs variance and answers (BTC, hourly):

| Window | Answers changed | Bad quote, in rungs | Variance kept | Strike ceiling |
|---|---|---|---|---|
| 1 minute | 0.0% | 0.94 | 99% | $100 |
| 2 minutes | 1.4% | 0.47 | 98% | $200 |
| 5 minutes | 3.1% | 0.19 | 94% | $500 |
| 10 minutes | 5.0% | 0.09 | 89% | $1,100 |
| 15 minutes | 6.4% | 0.06 | 83% | $1,700 |
| 30 minutes | 9.7% | 0.03 | 67% | $3,400 |

The proposal takes the shortest window under which a bad quote moves the average by at most a quarter of a rung: 5 minutes for an hourly bet
in both markets, and the options' 30 minutes for the daily and weekly bets, whose answers change for 1.9% and 1.2% of bets (BTC), as the
options' do, and whose rungs are wide enough that the same bad quote moves them 0.006 of one. The average of an
hourly bet starts 5 minutes before expiry, so the quote at the cut-off still prices the whole of it.

## The strike ladder

A rung is `alpha` standard deviations of the bet's life, in the quote's own deviation, and the ladder holds rungs out to `H` deviations either
side of the index, as round numbers: the strike step is the one of 1, 2, 2.5 and 5 times a power of ten nearest `alpha` times a
deviation at listing, in dollars. At `alpha` 0.5 adjacent yes prices at the money differ by 16 to 22 cents at the median level, which a trader reads as a
change of odds; at 0.25 they differ by 8 to 11 and the ladder holds twice the markets, at 0.75 by 27 to 35 (`results/ladder.csv`). The
length covers 2.5 deviations either side: history settles outside a ladder that long 4% to 6.5% of the time (the tails above), and the yes price at an
end rung is its floor, 2% to 4%.

| BTC at the minute data's last price, $83,700 | Hourly | Daily | Weekly |
|---|---|---|---|
| A deviation of the core at the median level | 26.6 bps | 150 bps | 435 bps |
| Strike step at the 10th, 50th and 90th percentile of the index | $100, $100, $200 | $500, $500, $1,000 | $2,000, $2,000, $2,500 |
| Rungs, same levels | 11, 13, 9 | 13, 15, 11 | 9, 11, 11 |
| Yes price step at the money | 0.18 | 0.16 | 0.22 |
| Settles outside the ladder | 6.5% | 5.1% | 5.5% |
| Series listed a year, one market | 113,900 | 5,500 | 570 |

ETH's steps at $2,534 are $5, $25 and $100 at the median level, with the same rung counts. The count of series is the cost of the ladder:
markets are never removed from the engine's state, and the hourly bets list 24 ladders a day, 114,000 series a year for each of the two
markets. At `alpha` 0.75 the hourly ladder is 7 rungs and 61,000 series, with yes prices 35 cents apart.

## Spread, cut-off and payout caps

**Spread.** The quote has two parts: a base spread, and a lag term. The base is twice the largest gap between a normal's price and the
share of history beyond a strike inside one deviation (the two sides' mean, so the sample's drift is not priced): 1.5 cents for an hourly bet, 3.0 for a
daily and 2.0 for a weekly for BTC, and 1.5, 2.5 and 1.5 for ETH. The lag term is what a client could win by acting on a move of the index
the quote has not yet priced: the price's change for the market's markout spread (1.68 bps for BTC and 2.53 for ETH, the launch
genesis's measure of the lag a fill can carry). A binary near expiry is very sensitive: at 15 minutes to an hourly expiry, with the quoted level at its median (24.8 points for BTC), a basis point at the money
moves the price 3.4 cents, so the lag term is the larger part of the spread there.

**Cut-off.** After it no new bet is taken. It is the shortest time before expiry at which the lag term at the money, at the median quoted level
of the kind, is within 5 cents, and no shorter than the window (`results/binary_cutoff.csv`, cents):

| Minutes to expiry | 10 | 15 | 20 | 30 | 45 | 60 |
|---|---|---|---|---|---|---|
| BTC hourly, 5-minute window, at the 10th percentile level (18.5) | 10.2 | 7.7 | 6.4 | 5.1 | 4.1 | 3.5 |
| BTC hourly, at the median level (24.8) | 7.6 | 5.7 | 4.8 | 3.8 | 3.0 | 2.6 |
| BTC hourly, at the 90th percentile level (34.7) | 5.4 | 4.1 | 3.4 | 2.7 | 2.2 | 1.9 |
| ETH hourly, at the median level (38.1) | 7.4 | 5.6 | 4.7 | 3.7 | 3.0 | 2.6 |
| BTC daily, 30-minute window, at the median level (28.7) | | | | 5.3 | 3.4 | 2.7 |
| ETH daily, at the median level (48.5) | | | | 4.8 | 3.0 | 2.4 |
| BTC weekly, at the median level (31.4) | | | | 4.9 | 3.1 | 2.4 |

An hourly bet is therefore open for its first 40 minutes. A daily bet closes 45 minutes before its expiry for BTC and 30 for ETH, and a
weekly bet 30. In the quietest tenth of hours the spread at the cut-off is wider (6.4 cents for an hourly BTC bet), so the quote also refuses a bet whose
spread would be over 10 cents, a guard that history's quiet hours do not reach at these cut-offs and a collapse in volatility would
(`results/binary_refusal.csv`). Selling a bet back stays open until the window starts. It is a trade against the same quote, and against the same caps
where it adds to the house's net payout; the study's days hold every bet to settlement.

**Caps.** The study asks what clients could build under the caps and what the house would lose on its worst day. A day is a draw from the
48,000 hourly windows of the index's history: the 24 hourly bets that settle in it, the daily one and, on a Friday, the weekly. Each series is filled by a Poisson flow to
the first cap it meets, with no hedging and no sell-backs. A bet is bought at the quote's price at its time (the core, the floors and the spread) and
settles on the average of its window. The flow takes yes or no on a day-wide lean, with a habit of buying the cheaper side, and favours near strikes. Two caps bound a series: the
per-expiry cap, the most the house can lose over all of an expiry's strikes whichever way it settles, and the per-strike cap, the most a single
strike's net payout can be. Each kind's standalone loss gets an equal share of the budget, and the caps scale together until the day's loss at
the 99.9th percentile is 5% of NAV, the options' own budget (`results/binary_ratio.csv`):

- The per-expiry cap does the work. Capacity, the contracts clients could trade a day, is 100% with the per-strike cap at four times the per-expiry one
  (BTC), 93% at twice, 86% at equal and 83% at half (ETH 93%, 87% and 81%), so a tight per-strike cap only throttles one strike. The proposal sets it at twice the per-expiry cap.
- The caps move with the flow (`results/binary_cases.csv`). Across the eight flows tried the per-expiry cap is 0.23% to 0.37% of NAV for hourly bets and 2.25% to
  2.7% for daily and weekly ones (BTC). The proposal takes the lowest, so the day's loss at the 99.9th percentile is within 5% under each flow: 3.9% to 5.0%
  (`results/binary_flows.csv`).
- A budget of 2.5% halves every cap, and one of 10% doubles them.

The day's loss at the proposed caps and the base flow, BTC: a profit of 0.4% at the median, then 1.5% at the 90th percentile, 3.1% at the 99th, 4.4% at the 99.9th and 5.4% at the 99.99th
of NAV (ETH 1.5%, 3.2%, 4.5%, 5.6%). Spread income if every series filled to its cap each day would be about 0.45% of NAV a day, a ceiling on the book's
revenue and not an estimate of it.

The payout ceilings of [the window](#the-settlement-window) are in dollars and bind first. A strike of an hourly BTC bet may pay at most $500, which is
under 0.46% of NAV for any NAV above $110,000; for a daily bet the ceiling is $315,500, smaller than 4.5% of NAV above
$7.0M. The hourly bets' size is bounded by what an attacker can move, not by the house's capital.

## The binary proposal

`results/binary_proposal.toml`, for the owner to confirm; the section and key names are a proposal. BTC's section, abridged:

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
staleness_ms = 300000
hour_factor_bps = [11628, 10429, 9325, 8354, 7742, 7996, 8129, 8553, 8960, 8585, 8053, 8626, 10088, 12468, 14828, 13295, 11236, 11708, 10624, 10514, 10326, 9482, 9653, 9398]

[[genesis.params.binaries.underlyings.tail_floors]]
remaining_up_to_ms = 7200000
up_bps = [[10000, 1750], [12500, 1320], [15000, 990], [17500, 760], [20000, 590], [25000, 370], [30000, 250], [35000, 170], [40000, 120]]
down_bps = [[10000, 1690], [12500, 1280], [15000, 980], [17500, 770], [20000, 600], [25000, 400], [30000, 260], [35000, 180], [40000, 130]]
# ... the daily and weekly tail floors

[[genesis.params.binaries.underlyings.expiries]]
kind = "hourly"
life_ms = 3600000
settlement_window_ms = 300000
cutoff_ms = 1200000
vol_ratio_bps = 5753
rung_spacing_sd_bps = 5000
strike_steps_tenths = [10, 20, 25, 50]
ladder_half_length_sd_bps = 25000
base_spread_bps = 150
max_spread_bps = 1000
max_strike_payout_tenth_bps = 456
max_expiry_payout_tenth_bps = 228
max_strike_payout_usdc = "500"
# ... the daily and weekly expiries, and ETH-USD's section, in the same form
```

| | BTC hourly | BTC daily | BTC weekly | ETH hourly | ETH daily | ETH weekly |
|---|---|---|---|---|---|---|
| Settlement window | 5 minutes | 30 minutes | 30 minutes | 5 minutes | 30 minutes | 30 minutes |
| Cut-off | 20 minutes | 45 minutes | 30 minutes | 20 minutes | 30 minutes | 30 minutes |
| Base spread | 1.5 cents | 3.0 cents | 2.0 cents | 1.5 cents | 2.5 cents | 1.5 cents |
| Per-expiry cap, share of NAV | 0.23% | 2.25% | 2.25% | 0.23% | 2.27% | 2.27% |
| Per-strike cap, share of NAV | 0.46% | 4.51% | 4.51% | 0.45% | 4.54% | 4.54% |
| Per-strike ceiling | $500 | $315,500 | $1,434,900 | $1,800 | $355,500 | $1,949,700 |

The proposal fixes five choices that the data does not: the loss budget (5% of NAV at the 99.9th percentile over a day) and its equal split among the three
kinds of expiry; the reach of a push (a quarter of a rung) and the length of a bad quote (a minute); the 5 cents the lag term may ask at the money at the cut-off and the 10 cents past which a bet is refused;
the books' refill (once a minute); and the index, not the series' level, as the quote's base.

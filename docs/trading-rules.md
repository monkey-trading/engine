# Trading rules

This page sets out the rules that apply to every account, with the values that the engine launches
with. The values come from [`config/production-genesis.toml`](../config/production-genesis.toml),
and [`crates/core`](../crates/core/README.md) documents the engine that enforces them.

- [Prices](#prices)
- [Orders](#orders)
- [Spreads](#spreads)
- [Profit fee](#profit-fee)
- [Financing](#financing)
- [Volume tiers](#volume-tiers)
- [Margin and close-out](#margin-and-close-out)
- [Sub-accounts](#sub-accounts)
- [Deposits, withdrawals and the exit](#deposits-withdrawals-and-the-exit)
- [MONKEY and staking](#monkey-and-staking)
- [Binary options](#binary-options)
- [Senior notes](#senior-notes)
- [Changes to the rules](#changes-to-the-rules)

Amounts are in US dollars. Rates are given in basis points, abbreviated to bps in the tables. One
basis point is one hundredth of one percent.

## Prices

Each market has a reference price, which the engine calculates from the quotes of independent
venues. The reference price is the median of the mid prices that the market's venues have quoted
within the last second.

A market can be traded only while at least its minimum number of venues have quoted within that
second. Their quotes must also agree to within the market's divergence limit. Every market requires
two venues, except the foreign exchange and futures markets below, which are priced from Massive
alone. When either
condition fails, the market has no price, and no order in it can be executed.

| Markets | Venues | Trading hours | Divergence limit |
| --- | --- | --- | --- |
| BTC-USD, ETH-USD, SOL-USD | Coinbase, Kraken | Always open | 25 bps |
| EUR-USD, GBP-USD, USD-JPY, AUD-USD | Massive | Sunday 17:00 to Friday 17:00, New York time | 5 bps |
| US500, US100, US30, XAU-USD, XAG-USD, WTI | Massive | CME Globex sessions | 10 bps |
| JP225 | Massive | Osaka Exchange day and night sessions | 10 bps |
| 20 US shares, from AAPL to ORCL | Massive, Alpaca | 09:30 to 16:00 New York time, excluding NYSE holidays | 10 bps |

A market can be traded only during its exchange's trading hours, and a quote received outside those
hours never sets its price.

Index and commodity markets are priced from their front-month futures contract. Massive is the only
source for these markets. They therefore have no price while Massive is unavailable, and no second
source checks a Massive quote.

When the contract rolls to the next month, the engine adds the price gap between the two contracts,
so that the roll does not move the market's price. A contract may stop being quoted before that gap
has been measured. The market then has no price until the contract has had none for seven days,
counting closed hours, while the next contract is listed.

Those seven days are counted again from each change of the next contract. The market then rolls at
the next contract's first quote past its roll time, and its price continues from its last price.

Accounts are held in US dollars. JP225 is quoted in yen, and its profits and losses are converted at
the engine's own USD-JPY price. JP225 therefore has no price whenever USD-JPY has none.

## Orders

Every order is executed against the house, the engine's own account, which takes the other side of
every trade. A buy order is executed at the reference price plus a spread, and a sell order at the
reference price less a spread.

In a fast-moving market, the execution price of a market order may be worse than the price you were
quoted. A market order is rejected if its execution price would be worse than the quoted price by
more than your maximum slippage. The exception is a market order placed in a market's pre-open
window, which executes at the reopening price.

You may set your own maximum slippage, but it cannot exceed the market's limit. That limit is 25 bps
on crypto, 5 bps on FX, 10 bps on indices and commodities, and 15 bps on shares.

A limit order is executed once its execution price, including the spread, reaches its limit or
better. A stop order is executed at the prevailing price once the reference price reaches its stop.

While a market is closed, its working orders wait. The market's reopening price triggers them as any
other price does, as [Pre-open window and reopening](#pre-open-window-and-reopening) describes. A
stop order then executes at that price, even if the price has gapped. A limit order executes only if
that price reaches its limit or better, and otherwise keeps waiting.

If a triggered order cannot be executed for any reason other than its price, the order is cancelled.
Insufficient margin in the account is one such reason.

Any order can be marked reduce-only, in which case it can only reduce an existing position. An order
that opens or increases a position in a share must be worth at least $10.

### Pre-open window and reopening

Every market reopens through a pre-open window. The window runs for the five minutes before each
opening of the market's session, whether the opening is daily, after a weekend or after a holiday.
The window therefore ends at the opening, and delays nothing.

When the trading server resumes after a rollback, every market enters a window of 30 minutes. A
crypto market, which never closes, enters a window only then. When two windows overlap, the market
stays in its window until the later one ends.

A rollback happens when the trading server is restored from a checkpoint, and when a standby server
takes over from a failed one. The standby continues from the last instruction that the failed server
signed, which can be a few seconds before the failure. It drops any instruction that the failed
server acknowledged after that point. A takeover that drops no instruction is not a rollback.

In the window you can place orders, cancel them, and set or move take profits, stop losses and
trailing stops, but nothing is executed. A market order waits for the reopening, and counts as a
working order until then. A guaranteed stop cannot be set while its market is in the window.

A close-all request and a pair or basket order execute at once, so a market in its window rejects
them. In a market in its window, no working order, take profit or stop loss is triggered, and no
account is closed out.

A window can end while its market is still closed. The market then takes no market order after the
window's end. The orders waiting from that window execute at the market's next reopening, through
that opening's window.

At the end of the window, the market takes one reopening price. That price is its reference price at
the end of the window, or its first reference price after that, and the market stays closed until it
has one.

Every waiting market order executes against that one price. So does every working order, take profit
and stop loss that the reopening price reaches. Each execution pays the spread of the market's
current stress level, even at level 0.

A waiting market order executes whatever price you were quoted when you placed it. A guaranteed stop
that the reopening price passes closes at its level. The executions happen in this order:

1. Guaranteed stops that the price passes.
2. Reduce-only orders, and the take profits and stop losses that the price reaches, together, in the
   order they were placed or last set.
3. Every other order, in the order it was placed.

When an execution changes the market's stress level, the take profits and stop losses that it brings
within reach execute before the next order, in step 2's order. Any others that the executions bring
within reach execute after the last order, as they do after the orders that any price triggers.

Exposure limits and margin are checked for each execution in that order, and an order that cannot be
executed is cancelled. Accounts below their close-out level are then closed out at the same price.

After a rollback, the trading server publishes, beside its status notice, the checkpoint that it
resumed from and the span of trading time rolled back. After a standby takes over, it publishes the
last instruction that the standby kept, in place of the checkpoint.

Every trade and request in the rolled-back span is undone. An order that you cancelled in that span
may therefore be working again, until you cancel it in the window.

### Linked orders

Two limit or stop orders in one market can be placed together as linked orders, on one signed
request that places both or neither. When the price fills either order, the other is cancelled.
Cancelling either order cancels both.

The usual pairs are a breakout and a pair of exits. A breakout is a buy stop above the price and a
sell stop below it, so that whichever way the market breaks opens a position and cancels the other
order. A pair of exits closes a position, such as a take profit as a limit order and a stop loss as
a stop order.

A reduce-only order in a pair is limited to the position when it fills, as one placed alone is, so
each exit can be sized to the whole position. The orders never rest partly filled. When the price
reaches one order, that order is filled in one piece, as a single order is, and the other is
cancelled.

If the price reaches both orders at once, the first of the two that can be filled is filled. If
either order cannot be executed when the price reaches it, both are cancelled.

Each order of a pair takes a place among your working orders, so a pair needs two free places. The
request that places a pair sets no take profit or stop loss.

### Pair and basket orders

One order can trade two to ten markets at once, such as gold against silver or BTC against ETH.
Every leg is executed, or none is. If any leg is rejected, whether for its slippage limit, a closed
market or the house's limit, nothing is executed and your account is left as it was.

Each leg is an ordinary market order of its own, with its own price, spread, profit fee and volume.
There is no discount for trading a pair. A pair or basket can be marked reduce-only, which closes
each of its legs at no more than the position you hold in that market.

Your margin is checked once, after the last leg, on the positions that all the legs leave. A pair
that adds risk is rejected if your equity would fall below the initial requirement.

A hedge that offsets itself in an offset group is checked against the requirement with its credit.
It can therefore be opened even though neither leg could be opened alone. A pair that only reduces
positions is checked only when it raises the requirement, as a single reducing order is.

The house's limits are checked leg by leg, in the order the legs are listed. Positions are kept per
market, so a leg adds to any position you already hold in that market. A pair is shown as one trade,
because its legs share an order, and it is closed with another pair order.

### Take profit and stop loss

You can attach a take profit and a stop loss to a position. Either level can be set on the order
that opens or adds to the position, or later by a separate request. An order that names only one
level leaves the other unchanged.

A separate request sets exactly the levels it names, so a request that names only one level removes
the other. A reduce-only order cannot set levels.

When the price at which the whole position would close, including the spread, reaches a take profit
or stop loss level, the whole position is closed. A take profit executes at its level or better. A
stop loss executes at the prevailing price, which may be worse than its level if the market gaps.

Levels are checked on every price update in their market. They are never checked while the market is
closed or in its pre-open window.

A new or moved level must lie at least the market's minimum distance beyond the price at which the
position would close. The same applies to a stop loss that becomes guaranteed. For a level set on a
working order, the distance is measured from the order's price instead.

The minimum distance for each market equals its closing spread cap, listed under
[Spreads](#spreads). The take profit and stop loss on a position count together as one working order
towards your limit. Closing or reversing the whole position removes both levels, but adding to it or
reducing it does not.

### Trailing stops

A stop loss can instead be a trailing stop, set as a distance in basis points. For a long position,
the stop stands that distance below the highest index price since you set it. It moves up as the
market makes new highs, but never down.

For a short position, the stop stands that distance above the lowest index price, and it moves down.
The position closes when the price at which it would close, including the spread, reaches the stop,
as with a stop loss.

The distance must be at least the market's minimum distance for levels, and at most 50%. The first
stop must also lie at least the minimum distance beyond the price at which the position would close.

A position has either a stop loss or a trailing stop, and setting one replaces the other. A trailing
stop uses the position's place among your working orders, as a stop loss does.

### Guaranteed stop

A market that offers guaranteed stops lets you mark a position's stop loss as guaranteed. When the
price at which the whole position would close reaches a guaranteed stop, the whole position closes.
It closes at exactly the stop's level, with no spread, even if the market has gapped past the level.
An ordinary stop loss closes at the prevailing price instead.

You pay a premium only if a guaranteed stop closes the position. The premium is a rate on the
position's value at the stop's level, and it is taken from your balance together with the loss. A
stop that is removed, or a position closed in any other way, pays nothing.

The rate is the market's base rate for a stop at the minimum distance. To that is added an amount
for each basis point that the stop lies beyond that distance, as the table below gives. A stop set
further out costs the house more, so it pays more.

Where the market has a rise per basis point, the rate is fixed when the stop is set or moved, and
does not change if the market's values change later. The distance counts in whole basis points,
rounded up, beyond the minimum distance at the stress level when the stop is set. In a market
without a rise per basis point, the stop pays the market's current rate.

While a guaranteed stop is set, its premium on the position as it stands is held back. It is held
back from the cash you can withdraw, and from the margin you can use for new positions. The
close-out level does not include it.

- A guaranteed stop must lie at least a minimum distance from the price at which the position would
  close, and at most a maximum distance from it. While the market is under stress, the minimum
  distance is wider, by a multiple that depends on the market's asset class.
- The maximum distance is the furthest at which the premium covers what a stop costs the house. It
  widens under stress by the same multiple as the minimum.
- An order or request that sets or moves a guaranteed stop beyond the maximum is rejected. A stop
  already set is not checked again if these distances change later.
- Only a market order can set a guaranteed stop on the order that opens or adds to a position. A
  limit or stop order cannot carry one. A request can mark the stop loss of an existing position as
  guaranteed.
- A position has one stop loss, ordinary or guaranteed. Adding to a position keeps its guarantee
  over the larger position.
- While a market is shut, or has no price, a guaranteed stop can be moved further away, made an
  ordinary stop, or removed. It cannot be set, or moved nearer, until the market has a price again.
- Where the market names a maximum distance, a stop moved further away while the market is shut must
  stay within that distance of the position's last price. While the market is open but has no price,
  the stop cannot be moved further away either.
- The house caps what it could lose on guaranteed stops if each market gapped by the budget that the
  house sets for it. There is a cap for each market, and a cap across all markets.
- A guaranteed stop, or an order that adds to a guaranteed position, is rejected when it would take
  the total past a cap. A working order whose execution would do so is cancelled when its price is
  reached. Stops already set stay.
- A split scales a guaranteed stop's level as it scales any level.

The premium rate and its rise with distance, the distances, the multiples and the caps are set for
each market. They move only after a notice of at least seven days or a vote, as spreads do.

| Market | Premium at the minimum, bps | Rise per bp of distance, bps | Minimum distance, bps | Maximum distance, bps |
| --- | --- | --- | --- | --- |
| BTC-USD | 8.1 | 0.2127 | 30 | 1000 |
| ETH-USD | 11.5 | 0.0938 | 50 | 1000 |
| SOL-USD | 11.8 | 0.0735 | 50 | 1000 |
| EUR-USD | 4.5 | 0.1555 | 20 | 400 |
| GBP-USD | 4.9 | 0.0791 | 20 | 250 |
| USD-JPY | 6.6 | 0.1006 | 20 | 400 |
| AUD-USD | 5.9 | 0.1998 | 20 | 300 |
| US500 | 12.6 | 0.2997 | 50 | 750 |
| US100 | 11.4 | 0.1837 | 50 | 1000 |
| US30 | 16.1 | 0.2673 | 50 | 500 |
| JP225 | 13.8 | 0.1158 | 50 | 1000 |
| XAU-USD | 13.7 | 0.1221 | 50 | 1000 |
| XAG-USD | 30.6 | 0.1277 | 100 | 1000 |
| WTI | 97.0 | 0.1807 | 300 | 1000 |
| AAPL | 47.5 | 0.2141 | 150 | 1000 |
| MSFT | 179.0 | 0.0001 | 750 | 1000 |
| NVDA | 53.8 | 0.1323 | 175 | 1000 |
| AMZN | 62.0 | 0.3077 | 200 | 1000 |
| GOOGL | 45.4 | 0.0802 | 150 | 1000 |
| META | 133.3 | 0.0001 | 400 | 1000 |
| TSLA | 77.1 | 0.0500 | 250 | 1000 |
| AVGO | 97.9 | 0.3276 | 300 | 1000 |
| BRK.B | 23.1 | 0.2896 | 75 | 500 |
| JPM | 46.3 | 0.1794 | 150 | 1000 |
| V | 29.9 | 0.2066 | 100 | 1000 |
| MA | 40.9 | 0.1569 | 125 | 750 |
| LLY | 54.9 | 0.1173 | 175 | 1000 |
| JNJ | 18.8 | 0.0561 | 75 | 500 |
| XOM | 32.4 | 0.0474 | 100 | 750 |
| WMT | 27.1 | 0.1250 | 100 | 1000 |
| COST | 21.2 | 0.1402 | 75 | 750 |
| NFLX | 166.1 | 0.2326 | 500 | 750 |
| AMD | 133.3 | 0.2439 | 400 | 1000 |
| ORCL | 126.6 | 0.2705 | 400 | 750 |

At stress level 1 or 2, a market's minimum distance is multiplied by its asset class's multiple. A
market at a stress level above 2 takes the level 2 multiple.

| Asset class | Level 1 | Level 2 |
| --- | --- | --- |
| Crypto | 7 | 15 |
| FX | 2 | 2.5 |
| Indices | 15 | 15 |
| Commodities | 10 | 10 |
| US shares | 2 | 2.5 |

### Knock-outs

Every market has a bull and a bear knock-out, named for it with `-BULL` and `-BEAR` after its
symbol. Each is priced by the same index as its market. A bull knock-out gains when the price rises,
and a bear knock-out gains when it falls.

You choose a level when you buy a knock-out. If the price at which your position would close reaches
the level, the whole position closes. It closes at exactly the level, with no spread, even if the
market has gapped past it. You can therefore never lose more than the margin held for the position.

- A buy opens a knock-out, or adds to one, and a sell only reduces or closes it. Only a market order
  trades a knock-out. You see a buy as a buy, and your position as positive, in a bear knock-out as
  in a bull one.
- The level must lie at least the market's guaranteed-stop minimum distance from the price, which is
  wider while the market is under stress. For a bull the level lies below the price, and for a bear
  above it. In either case it lies no further away than the distance at which the margin equals the
  position's value.
- The level must also lie at least your volume tier's margin floor from the price at which your
  order opens. The floor is 5% at tier 0 and 2% at tier 1, the same floors that cap the leverage of
  a CFD. It is read at the tier you hold when you place the order.
- The wider of the two distances applies, and an order inside it is rejected with a message naming
  your tier. No floor is added to the margin, which stays the most that the position can lose.
- An order that adds to a position names the level that the position holds. It is rejected while
  that level lies nearer to the add's execution price than a new level could. A new level must lie
  at least the largest of your tier's margin floor, the market's minimum level distance and its
  guaranteed-stop distance. To add in that case, close the position and open it again at a level
  that meets them.
- The level is a guaranteed stop, so it also lies at most the market's guaranteed-stop maximum
  distance from the price. That maximum widens under stress as the minimum does, and the minimum
  widens by the multiples that the market names for its stress levels. An order that adds to a
  position holds the level it names to the maximum distance too.
- A tier's margin floor may be wider than the maximum distance that the market names before any
  widening by stress. No level can then meet both, and the order is rejected whatever the stress
  level. A tier with a floor of 5%, for example, can open no knock-out in a market whose maximum
  distance is under 5%.
- The premium is the market's guaranteed-stop rate on the position's value at the level. Where the
  market names a premium that rises with distance, the rate is set when you open the position, from
  the level's distance beyond the minimum. It is kept for the position, including any later
  additions.
- You pay the premium only if the level is reached. While the position is open, the premium is held
  back from your cash. A position closed before the level, whether sold or closed at a take profit,
  costs nothing.
- The margin held back is the most that the position can lose, which is its units times the distance
  from its entry price to its level. It is held back from the cash you can withdraw, and from the
  margin you can use for new positions.
- Overnight financing is charged as it is on the underlying market, and your volume tier's discount
  applies.
- The level is fixed for the life of the position. To change it, close the position and open
  another. An order that adds to the position names the level it holds, and any other level is
  rejected. You may set a take profit, but not a stop loss, trailing stop or guaranteed stop.
- A knock-out trades only while its market is open. A level reached while the market is shut fills
  at the level when the market reopens.
- What the house could lose if the market gapped by the budget counts against the same caps as
  guaranteed stops, in each market and across all markets. An order that would pass a cap is
  rejected.

The premium rate, the minimum distance and the caps are those of the underlying market's guaranteed
stops. They move only after a notice of at least seven days or a vote.

A share split and a dividend apply to a market's knock-outs together with the market, so positions
and levels scale as the market's do. A split scales the level by its ratio, and a dividend never
moves it.

## Spreads

The spread is set in bands of position size, measured as the position's value in US dollars. A trade
pays each band's rate on the part of the position that falls inside that band. The spread is charged
both on the part of a trade that opens or increases a position and on the part that reduces or
closes one. A round trip therefore pays the spread twice.

The bounds of the first band below are those of an account at volume tier 2. An account at another
tier has a different first band, as [Volume tiers](#volume-tiers) describes.

| Markets | First band | Second band | Above the second band |
| --- | --- | --- | --- |
| BTC-USD | 2.0 bps to $2M | 4.0 bps to $10M | 8.0 bps |
| ETH-USD | 3.0 bps to $1M | 6.0 bps to $5M | 12.0 bps |
| SOL-USD | 2.0 bps to $1M | 4.0 bps to $5M | 8.0 bps |
| EUR-USD, GBP-USD | 0.4 bps to $10M | 0.8 bps to $50M | 1.6 bps |
| USD-JPY, AUD-USD | 0.5 bps to $10M | 1.0 bps to $50M | 2.0 bps |
| US500, US30 | 0.7 bps to $5M | 1.4 bps to $25M | 2.8 bps |
| US100 | 0.9 bps to $5M | 1.8 bps to $25M | 3.6 bps |
| JP225 | 1.0 bps to $5M | 2.0 bps to $25M | 4.0 bps |
| XAU-USD, XAG-USD, WTI | 2.0 bps to $2M | 4.0 bps to $10M | 8.0 bps |
| AMD, AVGO, LLY, NVDA, ORCL, TSLA | 3.0 bps to $500k | 6.0 bps to $2M | 12.0 bps |
| The other 14 shares | 2.0 bps to $500k | 4.0 bps to $2M | 8.0 bps |

The toxicity add-on and the stress level, described below, can widen the spread. However, the spread
charged on reducing or closing a position never exceeds the market's closing spread cap.

A market order that reverses a position is rejected when its blended spread would exceed that cap,
but a reduce-only order that closes the position still executes. A triggered order that the cap
rejects as a reversal closes the position where it can, and the rest of the order is cancelled. A
market order waiting for its market's reopening is handled in the same way.

| Markets | Closing spread cap |
| --- | --- |
| BTC-USD | 30 bps |
| ETH-USD, SOL-USD | 35 bps |
| FX | 17 bps |
| US500, US30 | 18 bps |
| US100, JP225 | 19 bps |
| XAU-USD, XAG-USD, WTI | 23 bps |
| AMD, AVGO, LLY, NVDA, ORCL, TSLA | 27 bps |
| The other 14 shares | 23 bps |

### Toxicity add-on

Every account starts at the best price. The engine measures how far the reference price moves in
your favour in the five seconds after each of your trades. It measures the move in units of the
market's typical five-second move over the last hour.

From these measurements, the engine calculates a toxicity score. The score is the number of standard
errors by which your recent advantage exceeds zero. Each trade is weighted by its size, up to four
times your average trade size, and the weights halve every seven days.

Once the score rests on at least 20 trades, a score of 4 adds 2 bps to the spread of every trade,
and a score of 8 adds 5 bps. A trade reversed at the same price within five seconds does not count
towards the score, and neither does a close-out.

### Stress levels

Each market has a stress level, which widens its spreads during turbulent conditions. The level
rises as soon as one of its triggers fires. It steps down once its triggers call for a lower level,
provided the current level has applied for at least five minutes. The operator can hold a market at
level 1 for at most 72 hours.

| Level | Size spread | Added spread | Triggers |
| --- | --- | --- | --- |
| 0 | Unchanged | None | None |
| 1 | Doubled | 2 bps | The venues' quotes diverge by more than 60% of the market's divergence limit. The reference price moves 0.75% within a minute. The house's net exposure in the market reaches 80% of its limit. |
| 2 | Quadrupled | 10 bps | The venues' quotes diverge by 95% of the limit. The reference price moves 2% within a minute. The house's net exposure reaches 95% of its limit. In every market at once, the house has lost money to its clients over the last 24 hours. |

## Profit fee

No fee is charged on a losing trade. On a winning trade, a share of the realised profit is charged
as a fee, after the spreads paid on opening and closing. The share falls the longer the position has
been held:

| Time held | Up to 10 s | 16 s | 25 s | 39 s | 1 min | 1.6 min | 2.5 min | 3.9 min | 6.1 min | 9.6 min | 15 min or more |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Fee | 100% | 91% | 82% | 73% | 64% | 55% | 46% | 37% | 28% | 19% | 10% |

Between the points in the table, the fee falls in a straight line, and is rounded up to the nearest
basis point. For a position held 15 minutes or more, the fee is your volume tier's base rate. That
rate is 10% at tiers 0 and 1, 9% at tier 2 and 8% at tier 3.

When you add to a position, its opening time becomes the size-weighted average of the times at which
each part was added. Any part held for longer than 15 minutes counts as 15 minutes old. Adding to a
position therefore neither restarts its holding time nor lets a large new trade benefit from the age
of a small old one.

Reducing a position leaves its opening time unchanged. Reversing a position closes all of it at its
holding time, and opens the remainder as a new position.

## Financing

A daily rollover takes place at 22:00 London time, on weekends and holidays as on any other day. At
each rollover, every open position pays or receives one day's financing on its value.

A long position pays the benchmark interest rate plus the market's markup. A short position receives
the benchmark rate less the markup, and pays the difference when the markup is the larger.

| Markets | Benchmark rate | Markup | Day count |
| --- | --- | --- | --- |
| BTC-USD, ETH-USD, SOL-USD | SOFR | 5% | 365 |
| EUR-USD | €STR | 1% | 360 |
| GBP-USD | SONIA | 1% | 365 |
| USD-JPY | SOFR | 1% | 360 |
| AUD-USD | AONIA | 1% | 365 |
| US500, US100, US30, XAU-USD, XAG-USD, WTI and the shares | SOFR | 2.5% | 360 |
| JP225 | TONA | 2.5% | 365 |

Benchmark rates come from each rate's official publisher. A rollover uses the most recent rate
published on or before its date, even if that rate is several days old. A market whose benchmark has
never had a published rate accrues no financing. Accounts at volume tiers 2 and 3 pay a markup
reduced by 10% and 20% respectively.

### Dividends and share splits

Dividends and splits take effect at the market's open on the ex-date. A long position in a share or
index receives the dividend less withholding tax, and a short position pays the full dividend.

A share split scales the positions, working orders and prices in that share together. Any fraction
of a unit that the split leaves is settled in cash.

## Volume tiers

Your volume tier depends on the trading volume you have built up over the last 30 days, counted in
UTC days. Every account starts at tier 0. The higher tiers require both a total volume and trading
on a minimum number of separate days. That is because no single day counts for more than the tier's
volume divided by that number of days.

| Tier | Volume over 30 days | Days of trading | First spread band | Maximum leverage | Working orders | Requests per second | Profit fee base | Markup reduction | MONKEY weighting |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0 | None | None | 25% of the tier 2 band | The market's own | 25 | 2 | 10% | None | Standard |
| 1 | $1M | 2 | 50% of the tier 2 band | The market's own, with 5% off each margin band | 50 | 5 | 10% | None | 1.1 times |
| 2 | $25M | 5 | The tier 2 band | The market's own, with 10% off each margin band | 100 | 10 | 9% | 10% | 1.25 times |
| 3 | $250M | 10 | 250% of the tier 2 band, up to the second band's bound | The market's own, with 15% off each margin band | 250 | 20 | 8% | 20% | 1.5 times |

The volume from opening a position counts once you have held the position for 60 seconds, so a
position opened and closed within a minute adds nothing. The volume from closing a position counts
five seconds after the trade, unless you reopen the position at the same price within those five
seconds. A close-out counts at once.

A tier can also take a share off every margin band of the initial requirement. A higher tier can
therefore open positions at more than the market's own leverage, as
[Margin and close-out](#margin-and-close-out) describes. Tier 1 takes 5% off each band, tier 2 takes
10% and tier 3 takes 15%, and tier 0 takes none.

Each discounted band is rounded up to the basis point. The first band of EUR-USD, 0.5% and 200x at
tier 0, is therefore 0.48% (208x), 0.45% (222x) and 0.43% (232x) at tiers 1 to 3. The first band of
BTC-USD, 1% and 100x, is 0.95% (105x), 0.9% (111x) and 0.85% (117x).

If your tier falls, no working order is cancelled and no position is closed. Only new orders beyond
the lower tier's limits are rejected.

## Margin and close-out

Margin is shared across all the positions in your account. Each market sets its margin as a
percentage of position value, in bands that rise as the position grows.

| Markets | Margin |
| --- | --- |
| BTC-USD, ETH-USD | 1% to $2M, 2% to $10M, 5% above |
| SOL-USD | 10% to $1M, 20% above |
| FX | 0.5% to $5M, 1% to $25M, 3% above |
| Indices | 0.5% to $5M, 1% to $25M, 5% above |
| Commodities | 1% to $2M, 5% above |
| Shares | 10% to $500k, 20% to $2M, 50% above |

Some markets move together, so positions in them can offset each other. These markets form offset
groups, each with a floor share:

| Group | Markets | Floor share |
| --- | --- | --- |
| FX | EUR-USD, GBP-USD, AUD-USD | 70% |
| Metals | XAU-USD, XAG-USD | 80% |
| US indices | US500, US100, US30 | 70% |

Within a group, each position counts its value times the market's loading, which is the share of the
group's moves that the market follows. The part of the long side that the short side offsets, and
the same part of the short side, is matched.

Matched exposure takes a credit off its margin. The credit is the margin less an allowance for each
market's own move and for the cost of closing the position. It is never more than the margin less
its floor share. Exposure that offsets nothing keeps its full margin, so this portfolio requirement
is never above the margin at the market's bands.

Opening or increasing a position, and making a withdrawal, must leave your equity at or above the
initial margin requirement. The initial requirement is the portfolio requirement at the market's
bands, less the share that your volume tier takes off each band, rounded up to the basis point.
While a market's weekend margin applies, the initial requirement is never below it.

The share is never more than what leaves the initial requirement at the close-out level, so a raised
close-out level can lower the share. A position on its own reaches the market's own leverage at a
tier that takes nothing off, and more at a tier that does. A hedged book in an offset group can
reach more.

A close-out on a price move always reads the market's bands, without the share. The start of a
weekend closure reads the share that your tier took off at that time, as
[Market closures](#market-closures) describes. A group gives no credit to the initial requirement
while one of its markets that you hold cannot be traded, because that market is closed or has no
price.

Closing one position of a hedge gives up its group's credit, and can raise the initial requirement.
An order that only reduces a position is checked like an order that adds to one when it would leave
the initial requirement higher. It is rejected if your equity would fall below that requirement.

Whether an order raises the requirement is judged with every group's credit kept. While one of a
group's markets cannot be traded, an order closing another leg of the group is therefore checked
too, even though the requirement shown falls. An order that lowers the requirement on that basis is
never checked.

A close-all, a triggered stop or limit order, a take profit or stop loss, and a close-out are never
rejected because closing a leg raises the requirement. A close-all of one market can therefore close
a leg that an order could not. A triggered order that opens, increases or turns around a position is
checked on the risk it adds, and is cancelled if that check fails.

The order preview shows, for any size, the execution price, the margin after the order, and any
reason why the order would be rejected.

The close-out level is half of the portfolio requirement. If your equity falls below the close-out
level, the engine closes one position or group at a time. It closes the one whose closing restores
your equity with the least value closed. If none would, it closes the one that improves your
standing the most for each dollar closed.

The positions in a group are closed together while all of them can be traded. A position in a market
that is closed or has no price waits until the market can be traded again. Meanwhile, the other
positions in its group are closed on their own.

After any trade, triggered order or close-all, your account is checked for close-out once all of
that request's trades are done. Any loss beyond your balance is borne by the house, not by you.

The house also limits its own exposure. An order that opens or increases a position, and raises the
house's net exposure in its market, is rejected if it would take that exposure past the market's
limit. It is also rejected if it would take the house's gross exposure across all markets past the
total limit.

A limit is the larger of a share of the house's net asset value and a fixed floor. The floors range
from $3.16 million for each share to $31.6 million for BTC-USD, with $61 million across all markets.

### Market closures

Margins do not change with the time of day or week. No market charges a higher margin before or
during a weekend or holiday closure. No limit on new positions or withdrawals applies ahead of a
closure, and no position is closed out because its market is about to close.

A price can move while its market is closed. When the market reopens, its reopening price may leave
an account below its close-out level, or with a loss larger than its balance. The account is then
closed out at that price, as described above, and the house bears any loss beyond the account's
balance. The house manages this risk through its spreads and its exposure limits.

The engine can apply a weekend margin, which is a higher margin over a market's closures of 40 hours
or more. No market carries one. A weekend margin can be added to a market only after seven days'
public notice. A market given one would raise only its own margin over its closures, and each offset
group would keep its credit.

At the start of a closure, the margin reads each of your positions at the share that your volume
tier takes off. The margin required ahead of the closure does the same. The weekend margin itself is
not lowered by that share.

## Sub-accounts

A wallet may open up to 10 sub-accounts. Each holds its own cash, positions and margin, so a
close-out in one never touches your other accounts. Your wallet signs for every sub-account, and a
session key that you register for a sub-account trades for that sub-account only. A sub-account is
screened, and checked for its declaration, as your wallet is.

Your standing is your wallet's, across all of your accounts. The volume you trade in any of them
counts toward one volume tier, at which every one of your accounts trades. That tier sets the first
spread band, the fee and financing discounts, the emissions boost and the margin floor for all of
them.

Your toxicity score is also one score. A trade in any of your accounts moves it, and its add-on
applies to every one of them. Each account still has its own limit on working orders and its own
request rate, at your tier's values.

MONKEY emissions weigh the losses of all your accounts together, and your wallet holds the whole
entitlement and claims it. If one of your sub-accounts loses more than its cash, the shortfall that
the house writes off is charged against your wallet's emissions, as your own would be. Your wallet
earns no emissions for a period that ends while any of your accounts holds negative cash.

A round trip is recognised only within one account. Opposite trades in two of your accounts
therefore each count toward your volume and your toxicity score.

You move cash between your accounts with a transfer that your wallet signs. A transfer is at least 1
USDC, and at most what the source account could withdraw. A deposit that the chain has not
finalised, and the margin that the source's positions need, therefore stay where they are.

A sub-account cannot withdraw, so move its cash to your main account and withdraw from there. A
deposit to a sub-account's address is credited to it once the sub-account is open, and waits until
then. In the exit, a sub-account's claim is paid to its address. Anyone can then deploy the
sub-account's contract there and sweep the USDC to your wallet.

Each sub-account is closed out on its own. One of your sub-accounts can therefore lose more than its
cash, with the house taking the shortfall, while another profits. That is the same as trading from
two wallets.

## Deposits, withdrawals and the exit

Collateral is USDC, held in the vault contract on Arbitrum One. A deposit must be between 10 and
1,000,000,000 USDC. A deposit can be used as margin once a majority of the server's RPC providers
report that Arbitrum has confirmed it. The deposit can be withdrawn once its block is final on
Ethereum.

Before an account's first deposit is credited or its first order is accepted, the account must sign
an eligibility declaration. The server screens both the account and the address of the client that
sends each declaration, order and withdrawal.

A withdrawal is paid in whole units of USDC's six decimal places. The engine rounds the amount you
request down to that unit, reserves the rounded amount from your balance, and leaves the remainder
in your balance. The rounded amount must be at least 10 USDC.

Withdrawals join a public first-in, first-out queue. If the vault holds too little USDC, the request
at the head of the queue is paid in part. Once a checkpoint that the vault has accepted includes the
approval, the enclave signs an authorisation for it. Anyone can submit that authorisation to the
vault within 24 hours. An authorisation that expires unpaid is signed again when its account asks.

The vault pays a withdrawal, a USDC distribution or a MONKEY claim only once the checkpoint it is
proven against was posted 60 minutes ago. That hour is the checkpoint's challenge window, in which a
false checkpoint can be stopped.

Withdrawals and USDC distributions proven against checkpoints younger than a day share a cap of a
tenth of the vault's USDC in any 24 hours. A payment past the cap waits until its checkpoint is a
day old, and is then paid whatever its size.

The payment's authorisation expires minutes after that, because it was signed once its checkpoint
was final. Once it has expired, the account asks for it to be signed again. The new authorisation
proves against the same checkpoint, unless the trading server has restarted or handed over to the
next operator since.

In that case, the new authorisation proves against a newer checkpoint. It then waits for that
checkpoint's 60 minutes and, past the cap, for its day.

An authorisation can also expire before its checkpoint is a day old, as it can when the chain's
clock runs ahead. It is then signed again in the same way, and paid. The account's payouts endpoint,
`GET /v1/accounts/{address}/payouts`, gives both times for each authorisation.

If the enclave stops posting checkpoints, the vault stops accepting deposits after one day. Once the
latest checkpoint past its challenge window was posted 14 days ago, anyone can start the vault's
exit against that checkpoint.

Each account then has 30 days to register the amount that the checkpoint shows it is owed. That
amount includes its equity at the checkpoint's prices and any unpaid withdrawals. The vault then
pays every claim in proportion to the USDC it holds.

`engine exit-proof` builds an account's claim from the public log. The archive's bucket holds that
log up to the vault's latest checkpoint, even with no server running.

## MONKEY and staking

MONKEY is a token minted against the vault's checkpoints. Every ten minutes, a fixed amount of
MONKEY is distributed among the traders who realised a loss in that period, in proportion to the
size of their losses. The amount is 100,000 MONKEY at launch, and it halves every 182.5 days.

Staked MONKEY earns a share of the house's net asset value above a reserve of $30.5 million. The
share is paid in USDC at the end of each day, to the extent that the house's cash covers it.
Unstaking takes 28 days. MONKEY is claimed from the MONKEY minter, and USDC distributions from the
vault, each with a proof against a checkpoint of the vault.

Under the launch vault's dispute contracts, a dispute that they settle can slash a staker's stake,
including its pending unstake. A proven fault of an operator slashes its self-bond. Slashed stake
earns nothing from the next day's distribution onward.

Each day's distribution first pays the bug bounty awards that a vote has approved, oldest first. At
launch, awards take at most 5% of the day's distribution, and at most 50,000 USDC. An award that a
day does not finish is paid on the following days, before any later award.

The stakers and the operator share what the awards leave, and a day that distributes nothing pays no
award. The [security model](security-model.md#monkey-staking-and-distributions) sets out the awards
and how they are approved.

## Binary options

A binary option is a yes or no bet on where BTC-USD or ETH-USD settles at a set time. Each strike is
a market named for its underlying, its expiry and its strike, such as `BTC-USD-20261021-D-100000`.

A yes contract pays 1 USD if the average index at expiry is at or above the strike, and a no
contract pays 1 USD if it is below. The most you can lose is the price you pay.

- **Expiries.** The engine lists a daily ladder of strikes for 08:00 UTC each day, and a weekly
  ladder for 08:00 UTC each Friday. It sets each ladder from the underlying's index and a volatility
  level that the operator sets.
- **Ladders.** A ladder covers two and a half standard deviations of the bet's life either side of
  the index. Its strikes are half a deviation apart, rounded to the round numbers that the market
  uses. A ladder is fixed once it is listed.
- **Buying and selling.** You buy at the strike's ask, with a market order for a whole number of
  contracts, at least one. A buy takes yes, or reduces a no holding you have. A sale takes no, at 1
  USD less the yes bid, or reduces a yes holding.
- **Closing first.** An order never turns a yes holding into a no holding, or a no holding into a
  yes holding. Close what you hold first.
- **Costs.** The price you pay leaves your cash at once. A binary needs no margin, charges no
  financing and no fee, and takes no stop or take profit. Its price and its payout are the whole
  cost and the whole return.
- **Prices.** A yes contract's price is the chance that the index settles at or above the strike,
  from the index, the volatility level and the time left. The price is kept at least a floor away
  from 0 and from 1, and that floor shrinks with the distance from the index.
- **Spread.** The ask and the bid lie half the spread either side of the price, in steps of 0.1
  cent. The spread is at least 3.5 cents, or twice the change in price that a small move in the
  index would make, whichever is more. A strike whose quote would need a spread over 20 cents takes
  no order.
- **No contracts.** A no contract's bid is 1 USD less the yes ask, and its ask is 1 USD less the yes
  bid. `GET /v1/binaries` shows every strike's prices.
- **Selling back.** You can sell a contract back before the cut-off at the bid, or a no contract at
  1 USD less the yes ask, whatever you paid. A sale can therefore pay less than you paid.
- **The cut-off.** From 45 minutes before expiry, nothing trades in the expiry's strikes until they
  settle.
- **Settlement.** A bet settles at the average of the underlying's index over the last 30 minutes
  before expiry. Each moment counts for as long as the index held at that value.
- **Payment.** Each winning contract pays 1 USD into your cash on the trading server's first tick
  after the expiry, or within a few ticks. The server ticks four times a second, and each tick pays
  at most 50,000 holdings, by strike and then by account. Prices and orders are handled between
  ticks.
- **Before payment.** Until your holding is paid, your account still shows it, with its contracts,
  what you paid and what it pays if it wins. It shows no price to sell it back at, and the strike
  stays in the list of binaries, past its cut-off. Once paid, the holding is gone and the payout is
  in your cash.
- **Void bets.** If the index was missing for more than 5 of the 30 minutes, every bet on the expiry
  is void, and each holder is refunded what they paid.
- **The index's availability.** Settlement is a deterministic result of the log, and of the index
  that the price feeds delivered. The host that runs the system controls when its feeds reach it, so
  it can leave the index missing for part of the window.
- **What a missing index does.** If the index is missing for up to a sixth of the window, the
  average changes slightly. If it is missing for longer, the bets are void and refunded.
- **The volatility level.** The operator sets each underlying's 30-day volatility level. It is
  bounded to 10 to 175 volatility points for BTC-USD, and 10 to 225 for ETH-USD. Sets are at least 5
  seconds apart.
- **Its steps.** The level moves by at most 0.75 points over any minute. Over any hour it moves by
  at most 6.5 points for BTC-USD, and 7.5 points for ETH-USD.
- **Its age.** A level prices for 10 minutes after it is set for BTC-USD, and 15 minutes for
  ETH-USD. While the level is older, every strike on the underlying takes no order, and a new level
  restarts them. Settlement is not affected, and no ladder is listed on an underlying with no level.
- **A strike's loss.** The most the house stands to lose is capped. A strike's loss is the larger of
  its yes contracts less the premiums its yes holders paid, and its no contracts less its no
  holders' premiums. A holder who sells back therefore cannot raise it.
- **Caps on a strike.** A strike's loss must stay within 1.536% of the house's capital for a daily
  BTC-USD strike, 1.526% for ETH-USD, 2.255% for a weekly BTC-USD strike and 2.139% for ETH-USD.
- **Caps on an expiry.** A daily expiry's worst settlement must stay within 1.152% of the house's
  capital (1.144% for ETH-USD), and a weekly's within 1.691% (1.604%).
- **Contracts per strike.** No strike takes more than 130,000 contracts of one side for a daily
  expiry. A weekly strike takes at most 740,000 for BTC-USD and 410,000 for ETH-USD.
- **Checks.** Every fill is checked, including a sale back, and passes unless it raises one of these
  measures past its cap, so a holder can always leave. `GET /v1/binaries` shows the contracts each
  side still takes.
- **Reduce-only.** While the market, the underlying or every market is reduce-only, only reducing is
  accepted. New bets on an underlying stop with it, and sales back continue.
- **Close-outs.** When an account is closed out, the bets it holds are sold back at the quote before
  any debt is written off. A bet in its cut-off waits for settlement, whose payout pays the debt
  first.
- **The exit.** If the vault's exit is ever started, a bet you hold is paid at the yes price's mid.
  That is the yes price for a yes contract, and 1 USD less it for a no contract. The mid is half the
  spread above what selling the bet back would pay.
- **An expired bet in the exit.** A bet whose expiry has passed is paid what it wins once the
  trading server has started settling after the expiry. That is 1 USD for a winning contract and
  nothing for a losing one. Before that, and when the expiry is void, it is paid at its last mid.
- **Terms.** The caps, spreads, ladders and bounds move only after a notice of at least seven days
  or a vote, and a lowered cap or ceiling may take effect at once. A change applies to ladders
  listed after it, and a ladder keeps the pricing model it was listed with.

## Senior notes

Senior notes lend USDC to the house for a coupon. They are for anyone, trader or not, who wants a
fixed return rather than a share of the house's profit, which belongs to MONKEY's stakers.

- **Subscribing.** You move cash you could withdraw into notes, at least 10 USD at a time. Your
  holding is a claim in USD. It is not margin, and your account's equity leaves it out. Subscribing
  is rejected until staking has been set up, because the coupon is added at each staking epoch's
  end.
- **Coupon.** Your claim grows by the coupon at the end of each day, raised by your volume tier's
  boost at that time. The coupon is owed before anything is distributed to stakers, the operator or
  bug bounty awards.
- **Losses.** Your notes lose value only once the house's own equity is gone. That equity is its net
  asset value less what the notes are worth. The notes then share what is left of the house's net
  asset value in proportion to their claims, and recover with it.
- **Capacity.** The notes' claims can be at most k times the house's own equity. Below the stakers'
  reserve of $30.5 million, only house capital given with no claim since the notes started counts
  toward it. The notes are closed at launch, because k is zero until a vote raises it.
- **Redeeming.** You can queue part or all of your claim, one request at a time, and subscribe no
  more until it is paid. It is paid into your cash 28 days after the request, or together with the
  request before it if that one is due later.
- **Redemption value.** A redemption is paid at the notes' value on the day it is paid, in the order
  requests were made, while the house's cash covers it. Asking for at least your claim as shown
  redeems all of it, with the coupon it earns while it waits. The part of a day's coupon not yet
  added when it is paid is not paid.
- **Terms.** Only a vote of the rotation set, weighted by the MONKEY staked with its members,
  changes the coupon, the tier boosts, k or the notices. The vote acts within limits that the
  protocol version sets.
- **Changes that hurt holders.** While anyone holds notes, a change that is worse for holders takes
  effect only after the cut notice, which is longer than the redemption notice. It also takes effect
  no earlier than the last queued request is due, so you can redeem before it applies.
- **The exit.** The vault's exit pays your notes at their value in the exit's checkpoint, with your
  other claims.

The coupon, the tier boosts and the cut notice at launch are still to be set.

## Changes to the rules

The operator lists markets, publishes benchmark interest rates, schedules dividends and share
splits, and can suspend new positions in one market or in all of them. No operator action can
prevent you from reducing or closing a position in a market that is open and has a price. Every
operator action is a signed instruction in the public log.

The following settings can change only after seven days' public notice:

- the profit fee, spreads, margins, financing markups, stress settings, volume tiers and weekend
  margins;
- each market's minimum venues, quote age and divergence limit;
- the futures contracts that a market rolls through.

A later futures contract can, however, be added at once to a market where no one holds a position. A
notice can be used only in the seven days after its time, and after that the change needs a new
notice. A market where positions are open always keeps the rules under which its venues can price
it.

Some of these settings can also change only within limits set at launch:

- the base profit fee can rise to at most one and a half times its launch rate, and never fall below
  it;
- the fee at each holding time can never fall below its launch value;
- each spread stays between its launch rate and twice that rate;
- each margin stays at or above its launch rate;
- each volume tier's benefits and margin discount stay at or below their launch values, and a margin
  discount never falls as the tier rises.

Once a market is listed, the operator can close it, shorten its trading hours or bring a closure
forward only with seven days' public notice.

When operator rotation is enabled, MONKEY stakers elect the operators, and one of them is drawn each
day to run the engine. The operator in office then receives a fifth of each staking distribution,
after bug bounty awards.

While rotation is enabled, the settings above can change only through a vote that carries more than
two thirds of the elected operators' stake. Only such a vote can approve a bug bounty award, once
for each advisory. Only such a vote can move the cap on what awards take, to between 5% and 20% of a
day's distribution and between 50,000 and 250,000 USDC.

A vote can also impose a restriction that tightens a setting at once. A restriction lapses after a
lifetime that the log records, which is at most seven days, and passing the same proposal again
renews it.

Each change to the rules takes effect as a new protocol version, which the log records. An old log
therefore replays under the rules that applied when it was written. The
[version list](../crates/core/src/protocol/versions.rs) describes what each version changed.

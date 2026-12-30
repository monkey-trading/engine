<!-- prose-check -->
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

Amounts are in US dollars. Rates are given in basis points (bps). One basis point is one hundredth
of one percent.

## Prices

Each market has a reference price, which the engine calculates from the quotes of independent
venues. The reference price is the median of the mid prices that the market's venues have quoted
within the last second. The engine and its API also call the reference price the index.

Each market's listing names the venues it takes quotes from, and the engine rejects a quote from
any other.

A market can be traded only while at least its minimum number of venues have quoted within that
second. Their quotes must also agree to within the market's divergence limit. The three crypto
markets require two venues. The other 31 markets require one venue. The foreign exchange and futures
markets below are priced from Massive alone, and the US shares from Alpaca alone. When either
condition fails, the market has no price, and no order in it can be executed.

A divergence limit compares a market's venues with each other. A market with one venue has nothing
to compare, so its divergence limit has no effect while it has one venue. The table lists those
limits as the market's configuration holds them.

| Markets | Venues | Trading hours | Divergence limit |
| --- | --- | --- | --- |
| BTC-USD, ETH-USD, SOL-USD | Coinbase, Kraken | Always open | 25 bps |
| EUR-USD, GBP-USD, USD-JPY, AUD-USD | Massive | Sunday 17:00 to Friday 17:00, New York time | 5 bps |
| US500, US100, US30, XAU-USD, XAG-USD, WTI | Massive | CME Globex sessions | 10 bps |
| JP225 | Massive | Osaka Exchange day and night sessions | 10 bps |
| 20 US shares, from AAPL to ORCL | Alpaca | 09:30 to 16:00 New York time, excluding NYSE holidays | 10 bps |

A market can be traded only during its exchange's trading hours, and a quote received outside those
hours never sets its price.

Index and commodity markets are priced from their front-month futures contract. Massive is the only
source for these markets and for the foreign exchange markets. **None of them has a price while
Massive is unavailable, and no second source checks a Massive quote.** In the same way, Alpaca is the
only source for the US shares. **None of them has a price while Alpaca is unavailable, and no second
source checks an Alpaca quote.**

When the contract rolls to the next month, the engine adds the price gap between the two contracts,
so that the roll does not move the market's price. A contract may stop being quoted before that gap
has been measured. The market then has no price until seven days have passed with no price from the
current contract.

The seven days count closed hours, and they count only while the next contract is listed. They start
again whenever the next contract changes. Once they have passed, the market rolls at the next
contract's first quote after that contract's roll time. The market's price then continues from its
last price, with no gap.

Accounts are held in US dollars. JP225 is quoted in yen, and its profits and losses are converted at
the engine's own USD-JPY price. JP225 therefore has no price whenever USD-JPY has none.

## Orders

Every order is executed against the house, the engine's own account, which takes the other side of
every trade. A buy order is executed at the reference price plus a spread, and a sell order at the
reference price less a spread.

In a fast-moving market, the execution price of a market order may be worse than the price you were
quoted. A market order is rejected if its execution price would be worse than the quoted price by
more than your maximum slippage. The exception is a market order placed in a market's
[pre-open window](#pre-open-window-and-reopening), which executes at the market's reopening price.

You may set your own maximum slippage, but it cannot exceed the market's limit. The limit depends on
the market's asset class.

| Asset class | Maximum slippage, bps |
| --- | --- |
| Crypto | 25 |
| FX | 5 |
| Indices and commodities | 10 |
| Shares | 15 |

A limit order is executed once its execution price, including the spread, reaches its limit or
better. A stop order is executed at the prevailing price once the reference price reaches its stop.

An order that waits for its price is a working order. Each account can hold only a limited number of
working orders, and its [volume tier](#volume-tiers) sets the limit.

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
The window therefore ends at the opening, so the market opens at its usual time.

The trading server can also resume after a rollback, which undoes the most recent trading. A
checkpoint is a fingerprint of the whole state, which the trading server signs and posts to the
vault. The vault is the contract on Arbitrum One that holds the USDC collateral. A standby server is
a second trading server that follows the first and can take over from it.

A rollback happens when the trading server is restored from a checkpoint, and when a standby server
takes over from a failed one. The standby continues from the last instruction that the failed server
signed, which can be a few seconds before the failure. The standby drops any instruction that the
failed server acknowledged after that point. A takeover that drops no instruction is not a rollback.

When the trading server resumes after a rollback, every market enters a window of 30 minutes. A
crypto market, which never closes, enters a window only then. When two windows overlap, the market
stays in its window until the later one ends.

In the window you can place orders, cancel them, and set or move take profits, stop losses and
trailing stops, but nothing is executed. A market order waits for the reopening, and counts as a
working order until then. A guaranteed stop cannot be set while its market is in the window.

A close-all request closes the whole position in each market it names, up to 1,000,000,000 units of
the market. A larger position needs a further request. A close-all request and a pair or basket
order execute at once, so a market in its window rejects them. In a market in its window, no working
order, take profit or stop loss is triggered, and no account is closed out.

A window can end while its market is still closed. The market then rejects every new market order
after the window's end. The orders waiting from that window execute at the market's next reopening,
through that opening's window.

At the end of the window, the market sets one reopening price. If the market has a reference price
at the end of the window, that price is the reopening price. Otherwise the market stays closed, and
its first reference price after that is the reopening price.

Every waiting market order executes against that one price. So does every working order, take profit
and stop loss that the reopening price reaches. You pay the spread of the market's current
[stress level](#stress-levels) on each execution, even at level 0.

A waiting market order executes at the reopening price, whatever price you were quoted when you
placed it. A guaranteed stop
that the reopening price passes closes at its level. The executions happen in this order:

1. Guaranteed stops that the price passes.
2. Reduce-only orders, and the take profits and stop losses that the price reaches, together, in the
   order they were placed or last set.
3. Every other order, in the order it was placed.

An execution can change the market's stress level, and so move the price at which other positions
would close. Take profits and stop losses that such a change brings within reach execute before the
next order, in step 2's order.

The executions can also bring other take profits and stop losses within reach without changing the
stress level. These execute after the last order, as they do after the orders that any price
triggers.

At a reopening, a take profit or stop loss that an order names is set when that order executes.
It then waits for its turn in step 2's order, after every take profit and stop loss already set.

Exposure limits and margin are checked for each execution in that order, and an order that cannot be
executed is cancelled. Accounts below their [close-out level](#margin-and-close-out) are then closed
out at the same price.

After a rollback, the trading server publishes the checkpoint that it resumed from and the span of
trading time rolled back. Both appear with the status notice. The operator is the party that runs
the trading server, and the status notice is a short message that the operator posts for all
clients. After a takeover that rolls back, the standby publishes the last instruction that it kept,
in place of the checkpoint.

**Every trade and request in the rolled-back span is undone. An order that you cancelled in that
span may therefore be working again, until you cancel it in the window.**

### Linked orders

Two limit or stop orders in one market can be placed together as linked orders, on one signed
request that places both or neither. When either order is executed, the other is cancelled.
Cancelling either order cancels both.

The usual pairs are a breakout and a pair of exits. A breakout is a buy stop above the price and a
sell stop below it. Whichever way the market breaks, one order opens a position, and the other order
is cancelled.

A pair of exits, such as a take profit as a limit order and a stop loss as a stop order, closes a
position. A reduce-only order in a pair executes for no more than the position held when it fills,
as any reduce-only order does. Each exit can therefore be sized to the whole position.

A linked order is never left partly filled. When the price reaches one order, that order executes in
full, as a single order does, and the other order is cancelled.

If the price reaches both orders at once, the first of the two that can be filled is filled. If
either order cannot be executed when the price reaches it, both are cancelled.

Each order of a pair takes a place among your working orders, so a pair needs two free places. The
request that places a pair sets no take profit or stop loss.

### Pair and basket orders

One order can trade two to ten markets at once, such as gold against silver or BTC against ETH. The
part of the order in each market is a leg. Every leg is executed, or none is. If any leg is
rejected, whether for its slippage limit, a closed market or the house's limit, nothing is executed
and your account is left as it was.

Each leg is an ordinary market order of its own, with its own price, spread, profit fee and volume.
There is no discount for trading a pair. A pair or basket can be marked reduce-only, which closes
each of its legs at no more than the position you hold in that market.

Your margin is checked once, after the last leg, on the positions that all the legs leave. A pair
that adds risk is rejected if your equity would fall below the
[initial requirement](#margin-and-close-out). The initial requirement is the margin that your equity
must cover after you open or increase a position.

Some markets form offset groups, whose positions can offset each other and so need less margin, as
[Margin and close-out](#margin-and-close-out) describes. A pair that hedges itself within an offset
group is checked against the requirement with that reduction. Such a pair can therefore be opened
even though neither leg could be opened alone.

A pair that only reduces positions is checked only when it raises the requirement, as a single
reducing order is.

The legs may leave you with no open positions and a negative cash balance. Any
[binary option bets](#binary-options) you hold are then sold back and any debt that remains is
written off, as in a close-out. A bet that cannot be sold back, such as one past its cut-off, waits
for settlement, and its payout pays the debt first.

The trading server sells the bets back and writes the debt off only once, after every leg has been
executed and your margin has been checked. A rejected pair or basket therefore sells no bet back.

A pair or basket is rejected if a leg before the last leaves you with no open positions and a
negative cash balance. Your bets are not sold back to pay for the legs after it.

The house's limits are checked leg by leg, in the order the legs are listed. Positions are kept per
market, so a leg adds to any position you already hold in that market. A pair is shown as one trade,
because its legs share an order. You close the pair with another pair order.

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

Each market has a minimum level distance, which equals its closing spread cap, listed under
[Spreads](#spreads). A new or moved level must lie at least the minimum level distance beyond the
price at which the position would close. The same applies to a stop loss that becomes guaranteed.
For a level set on a working order, the distance is measured from the order's price instead.

The take profit and stop loss on a position count together as one working order towards your
working-order limit. Closing or reversing the whole position removes both levels, but adding to it
or reducing it does not.

### Trailing stops

A stop loss can instead be a trailing stop, set as a distance in basis points. For a long position,
the stop stands that distance below the highest reference price since you set it. It moves up as the
market makes new highs, but never down.

For a short position, the stop stands that distance above the lowest reference price, and it moves
down.
The position closes when the price at which it would close, including the spread, reaches the stop,
as with a stop loss.

The distance must be at least the market's minimum level distance, and at most 50%. The first stop
must also lie at least the minimum level distance beyond the price at which the position would
close.

A position has either a stop loss or a trailing stop, and setting one replaces the other. A trailing
stop uses the position's place among your working orders, as a stop loss does.

### Guaranteed stop

A market that offers guaranteed stops lets you mark a position's stop loss as guaranteed. When the
price at which the whole position would close reaches a guaranteed stop, the whole position closes.
It closes at exactly the stop's level, with no spread, even if the market has gapped past the level.
An ordinary stop loss closes at the prevailing price instead.

You pay a premium only if a guaranteed stop closes the position. The premium is a rate on the
position's value at the stop's level, and it is taken from your balance together with the loss. You
pay no premium for a stop that is removed, or for a position closed in any other way.

Each market that offers guaranteed stops has a guaranteed-stop minimum distance. A guaranteed stop
can lie no nearer than that distance to the price at which the position would close.

The rate is the market's base rate for a stop at the guaranteed-stop minimum distance. To that is
added an amount for each basis point that the stop lies beyond that distance, as the table below
gives. A stop set further out costs the house more, so its premium is higher.

Some markets have a rise per basis point of distance. In those markets, the rate is fixed when the
stop is set or moved. A later change to the market's values does not change it.

The rate uses the stop's distance beyond the guaranteed-stop minimum distance that applies at the
stress level when the stop is set. That distance is rounded up to a whole number of basis points. In
a market that has no rise per basis point, you pay the market's current rate.

While a guaranteed stop is set, its premium on the position as it stands is held back. It is held
back from the cash you can withdraw, and from the margin you can use for new positions. The
close-out level does not include it.

- A guaranteed stop must lie at least the guaranteed-stop minimum distance from the price at which
  the position would close, and at most a maximum distance from it. While the market is under
  stress, the guaranteed-stop minimum distance is wider, by a multiple that depends on the market's
  asset class.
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
  ordinary stop, or removed. The stop cannot be set, or moved nearer, until the market has a price
  again.
- Some markets have a maximum distance. In those markets, a stop moved further away while the market
  is shut must stay within that distance of the position's last price. While such a market is open
  but has no price, the stop cannot be moved further away at all.
- The house caps what it could lose on guaranteed stops. It measures that loss as if each market's
  price jumped past every stop by a gap that the house sets for that market, the gap budget. There
  is a cap for each market, and a cap across all markets.
- A guaranteed stop, or an order that adds to a guaranteed position, is rejected when it would take
  that loss past a cap. A working order whose execution would do so is cancelled when its price is
  reached. Guaranteed stops already set remain set.
- A split scales a guaranteed stop's level as it scales any level.

The premium rate and its rise with distance, the distances, the multiples and the caps are set for
each market. They move only after a notice of at least seven days or a vote, as spreads do.

| Market | Premium at the minimum, bps | Rise per bp of distance, bps | Guaranteed-stop minimum distance, bps | Maximum distance, bps |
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

At stress level 1 or 2, a market's guaranteed-stop minimum distance is multiplied by its asset
class's multiple. A market at a stress level above 2 uses the level 2 multiple.

| Asset class | Level 1 | Level 2 |
| --- | --- | --- |
| Crypto | 7 | 15 |
| FX | 2 | 2.5 |
| Indices | 15 | 15 |
| Commodities | 10 | 10 |
| US shares | 2 | 2.5 |

### Knock-outs

Every market has a bull and a bear knock-out, named for it with `-BULL` and `-BEAR` after its
symbol. Each knock-out is priced from its market's reference price. A bull knock-out gains when the
price rises, and a bear knock-out gains when it falls.

You choose a level when you buy a knock-out. If the price at which your position would close reaches
the level, the whole position closes. It closes at exactly the level, with no spread, even if the
market has gapped past it. You can therefore never lose more than the margin held for the position.

- A buy opens a knock-out, or adds to one, and a sell only reduces or closes it. Only a market order
  trades a knock-out. You see a buy as a buy, and your position as positive, in a bear knock-out as
  in a bull one.
- The level must lie at least the market's guaranteed-stop minimum distance from the price at which
  the position would close. That distance is wider while the market is under stress. For a bull the
  level lies below the price, and for a bear above it. In either case it lies no further away than
  the distance at which the margin equals the position's value.
- Your [volume tier](#volume-tiers) is set by your trading volume over the last 30 days. A tier can
  have a margin floor, a minimum margin rate. The same floor is the least rate of every margin band
  in your initial requirement, as [Margin and close-out](#margin-and-close-out) describes.
- Where your tier has a margin floor, the level must also lie at least that floor from the price at
  which your order opens. No tier has a margin floor at launch, so the guaranteed-stop distances
  alone limit the level.
- Where your tier has a floor, the level must meet the wider of the two distances. An order whose
  level lies nearer than that is rejected, with a message naming your tier. The floor that applies
  is your tier's when you place the order. No floor is added to the margin, which stays the most
  that the position can lose.
- An order that adds to a position specifies the level that the position holds. That level must meet
  the distances that a new level must meet when the order is placed.
  - It must lie at least the wider of the minimum level distance and the guaranteed-stop minimum
    distance from the price at which the position would close.
  - If your tier has a margin floor, the level must also lie at least that floor from the order's
    execution price.
- An order that adds to a position is rejected if its level does not meet these distances. To add in
  that case, close the position and open it again at a level that meets them.
- The level is a guaranteed stop, so it also lies at most the market's guaranteed-stop maximum
  distance from the price. That maximum widens under stress as the minimum does, and the minimum
  widens by the multiples that the market has for its stress levels. The level that an order adding
  to a position specifies must also lie within the maximum distance.
- A tier's margin floor may be wider than the market's maximum distance, as the table under
  [Guaranteed stop](#guaranteed-stop) lists it. No level can then meet both, and the order is
  rejected whatever the stress level. A tier with a floor of 5%, for example, could open no
  knock-out in a market whose maximum distance is under 5%.
- The premium is the market's guaranteed-stop rate on the position's value at the level. Where the
  market has a premium that rises with distance, the rate is set when you open the position, from
  the level's distance beyond the minimum. It is kept for the position, including any later
  additions.
- You pay the premium only if the level is reached. While the position is open, the premium is held
  back from your cash. You pay no premium for a position closed before the level, whether sold or
  closed at a take profit.
- The margin held back is the most that the position can lose, which is its units times the distance
  from its entry price to its level. It counts toward your initial requirement, with the premium, so
  it is held back from the cash you can withdraw and from the margin you can use for new positions.
- A knock-out market's own margin band is 1 basis point of the position's value. The position
  therefore adds almost nothing to your close-out level.
- Overnight financing is charged as it is on the underlying market, and your volume tier's discount
  applies.
- The level is fixed for the life of the position. To change it, close the position and open
  another. An order that adds to the position must specify the level that the position holds, and
  any other level is rejected. You may set a take profit, but not a stop loss, trailing stop or
  guaranteed stop.
- A knock-out trades only while its market is open. The price can pass a knock-out's level while the
  market is shut. The position then closes at the level when the market reopens.
- What the house could lose if the market's price jumped by its gap budget counts against the same
  caps as guaranteed stops, in each market and across all markets. An order that would pass a cap is
  rejected.

The premium rate, the minimum distance and the caps are those of the underlying market's guaranteed
stops. They move only after a notice of at least seven days or a vote.

A share split and a dividend apply to a market's knock-outs together with the market, so positions
and levels scale as the market's do. A split scales the level by its ratio, and a dividend never
moves it.

## Spreads

The spread is set in bands of position size, measured as the position's value in US dollars. On each
trade, you pay each band's rate on the part of the position that falls inside that band. The spread
is charged both on the part of a trade that opens or increases a position and on the part that
reduces or closes one. If you open and then close a position, you therefore pay the spread twice.

The limits of the first band below are those of an account at volume tier 2. An account at another
tier has a different first band, as [Volume tiers](#volume-tiers) describes.

| Markets | First band | Second band | Above the second band |
| --- | --- | --- | --- |
| BTC-USD | 2.0 bps to $2M | 4.0 bps to $10M | 8.0 bps |
| ETH-USD | 3.0 bps to $1M | 6.0 bps to $5M | 12.0 bps |
| SOL-USD | 2.6 bps to $1M | 4.0 bps to $5M | 8.0 bps |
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

A market order that reverses a position is rejected when its blended spread would exceed that cap.
The blended spread is the spread that the whole order pays per unit, across both the part that
closes the position and the part that opens the new one. A reduce-only order that closes the
position still executes.

A triggered order that the cap rejects as a reversal executes the part that closes the position, if
that part can be executed. The rest of the order is cancelled. If the closing part cannot be
executed either, the whole order is cancelled, and the position stays open. A market order waiting
for its market's reopening is handled in the same way.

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

Every account starts with no toxicity add-on. The engine measures how far the reference price moves
in your favour in the five seconds after each of your trades. It measures the move in units of the
market's typical five-second move over the last hour. That measurement is the trade's markout.

From these measurements, the engine calculates a toxicity score. The score is the weighted sum of
your markouts, divided by the square root of the sum of the squared weights. Markouts that reflect
only chance keep the score near zero. The score therefore counts how many standard errors your
recent advantage lies above zero, where a standard error is the variation that chance alone
produces.

Each trade is weighted by its size, up to four times your average trade size. Both sums decay, so a
trade's weight in each halves every seven days.

Once the score is based on at least 20 trades, a score of 4 adds 2 bps to the spread of every trade.
A score of 8 adds 5 bps. A trade reversed at the same price within five seconds does not count
towards the score, and neither does a close-out.

### Stress levels

Each market has a stress level, which widens its spreads during turbulent conditions. The level
rises as soon as one of its triggers fires. The level cannot step down until the current level has
applied for at least five minutes. After that, it steps down once its triggers call for a lower
level.

The operator, who runs the trading server, can hold a market at level 1 for at most 72 hours.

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

Reducing a position leaves its opening time unchanged. An order that reverses a position closes the
whole position, and the profit fee on it uses the position's holding time. The rest of the order
opens a new position.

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
| 3 | $250M | 10 | 250% of the tier 2 band, up to the second band's upper limit | The market's own, with 15% off each margin band | 250 | 20 | 8% | 20% | 1.5 times |

The MONKEY weighting multiplies the losses on which your share of
[MONKEY rewards](#monkey-and-staking) is based.

The volume from opening a position counts once you have held the position for 60 seconds, so a
position opened and closed within a minute adds nothing. The volume from closing a position counts
five seconds after the trade, unless you reopen the position at the same price within those five
seconds. A close-out counts at once.

A tier can also give a margin discount, which lowers every margin band of the initial requirement by
a share. A higher tier can therefore open positions at more than the market's own leverage, as
[Margin and close-out](#margin-and-close-out) describes. The discount is 5% at tier 1, 10% at tier 2
and 15% at tier 3, and tier 0 has none.

Each discounted band is rounded up to the basis point. The table shows the effect on the first
margin band of EUR-USD and of BTC-USD.

| Tier | EUR-USD first band | EUR-USD leverage | BTC-USD first band | BTC-USD leverage |
| --- | --- | --- | --- | --- |
| 0 | 0.5% | 200x | 1% | 100x |
| 1 | 0.48% | 208x | 0.95% | 105x |
| 2 | 0.45% | 222x | 0.9% | 111x |
| 3 | 0.43% | 232x | 0.85% | 117x |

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
groups. A group's floor share is the part of its matched positions' margin that the group's credit,
described below, never removes.

| Group | Markets | Floor share |
| --- | --- | --- |
| FX | EUR-USD, GBP-USD, AUD-USD | 70% |
| Metals | XAU-USD, XAG-USD | 80% |
| US indices | US500, US100, US30 | 70% |

Within a group, each position counts its value times the market's loading, which is the share of the
group's moves that the market follows. The part of the long side that the short side offsets, and
the same part of the short side, is matched.

A credit reduces the margin that matched exposure requires. The credit is the matched exposure's
margin, less an allowance for each market's own move and for the cost of closing the position. The
credit is never more than that margin less the group's floor share of it.

The allowance for a market's own move is its residual shock, a number of basis points of the matched
part of the position's value. It is not a number of basis points of that value times the loading.

Your portfolio requirement is the margin of all your positions at the market's bands, less every
group's credit. Exposure that offsets nothing keeps its full margin. The portfolio requirement is
therefore never above the margin at the market's bands.

Opening or increasing a position, and making a withdrawal, must leave your equity at or above the
initial margin requirement. The initial requirement is the portfolio requirement with each band
lowered by your volume tier's margin discount, rounded up to the basis point. While a market's
weekend margin applies, the initial requirement is never below it.

Each band of the initial requirement is also never below your tier's margin floor, if your tier has
one. No tier has a margin floor at launch.

The close-out level, described below, limits the discount. The discount never takes the initial
requirement below the close-out level, so a raised close-out level can lower the discount. A
position on its own reaches the market's own leverage at tier 0, and more at a tier with a discount.
A hedged book in an offset group can reach more.

A close-out on a price move always uses the market's bands, with no discount. A close-out at the
start of a weekend closure uses the discount of your tier at that time, as
[Market closures](#market-closures) describes. A group gives no credit to the initial requirement
while you hold one of its markets that cannot be traded, because that market is closed or has no
price.

Closing one position of a hedge gives up its group's credit, and can raise the initial requirement.
An order that only reduces a position is checked like an order that adds to one when it would leave
the initial requirement higher. The order is rejected if your equity would fall below that
requirement.

To decide whether an order raises the requirement, the engine compares the requirement before and
after the order, with every group's credit counted. This comparison counts the credit even of a
group with a market that cannot be traded, although the requirement that applies to your account
leaves that credit out.

While one of a group's markets cannot be traded, an order closing another position of the group can
therefore be checked, even though the requirement shown falls. An order that lowers the requirement
in the comparison is never checked.

A close-all request, a triggered stop or limit order, a take profit or stop loss, and a close-out
are never rejected because closing a position raises the requirement. A close-all request for one
market can therefore close a position that an order could not. A triggered order that opens,
increases or reverses a position is checked on the risk it adds, and is cancelled if that check
fails.

The order preview shows, for any size, the execution price, the margin after the order, and any
reason why the order would be rejected.

The close-out level is half of the portfolio requirement. If your equity falls below the close-out
level, the engine closes one position or group at a time. If closing some position or group would
bring your equity back to at least the close-out level, it closes the one that does so with the
least value closed.

If none would, the engine looks at your equity less the close-out level. For each position or group,
it calculates how much closing that position or group would change this amount, for each dollar of
value closed. It closes the one that raises the amount most for each dollar closed. When every one
would lower the amount, the engine closes the one that lowers the amount least for each dollar
closed.

The positions in a group are closed together while all of them can be traded. A position in a market
that is closed or has no price waits until the market can be traded again. Meanwhile, the other
positions in its group are closed on their own.

After any order, triggered order, take profit, stop loss or close-all request, your account is
checked for close-out once every trade that it causes is done. Any loss beyond your balance is borne
by the house, not by you.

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

**A price can move while its market is closed. When the market reopens, its reopening price may
leave an account below its close-out level, or with a loss larger than its balance.** The account is
then closed out at that price, as described above, and the house bears any loss beyond the
account's balance. The house manages this risk through its spreads and its exposure limits.

The engine can apply a weekend margin, which is a higher margin over a market's closures of 40 hours
or more. No market carries one. A weekend margin can be added to a market only after seven days'
public notice. A market given one would raise only its own margin over its closures, and each offset
group would keep its credit.

In a market given a weekend margin, your positions in it need that margin from two hours before the
closure until the market reopens. In that time, an order that adds risk in any market, and a
withdrawal, must leave your equity at or above the requirement with the weekend margin. An account
below that requirement when the closure starts is closed out.

The requirement before the closure and the check when it starts both lower the margin of each of
your positions by your volume tier's margin discount. The weekend margin itself is not lowered by
the discount.

## Sub-accounts

A wallet may open up to 10 sub-accounts. Each holds its own cash, positions and margin, so a
close-out in one never touches your other accounts. Your wallet signs for every sub-account. A
sub-account is screened as your wallet is. Your wallet's
[eligibility declaration](#deposits-withdrawals-and-the-exit) covers it, and it needs no declaration
of its own.

A session key is a short-lived key, typically held in your browser, that you register so that it can
place and cancel orders without your wallet signing each one. A session key that you register for a
sub-account trades for that sub-account only.

Your wallet and all of its sub-accounts share one volume tier, one toxicity score and one
[MONKEY](#monkey-and-staking) reward calculation. The volume you trade in any of your accounts
counts toward the one volume tier, at which every one of your accounts trades. That tier sets the
first spread band, the fee and financing discounts, the MONKEY weighting and the margin floor for
all of them.

A trade in any of your accounts moves the one toxicity score, and its add-on applies to every one of
your accounts. Each account still has its own limit on working orders and its own
request rate, at your tier's values.

MONKEY rewards weigh the losses of all your accounts together, and your wallet holds the whole
entitlement and claims it. One of your sub-accounts can lose more than its cash. The shortfall that
the house writes off is then charged against your wallet's MONKEY rewards, as a shortfall in your
main account would be.

Your wallet earns no MONKEY for a [reward period](#monkey-and-staking) that ends while any of your
accounts holds negative cash.

A round trip is a trade reversed at the same price within five seconds. A round trip is
recognised only within one account. Opposite trades in two of your accounts
therefore each count toward your volume and your toxicity score.

You move cash between your accounts with a transfer that your wallet signs. A transfer is at least 1
USDC, and at most what the source account could withdraw. A deposit that the chain has not
finalised, and the margin that the source's positions need, therefore stay where they are.

A sub-account cannot withdraw, so move its cash to your main account and withdraw from there. A
deposit to a sub-account's address is credited to it once the sub-account is open, and waits until
then. In the [exit](#deposits-withdrawals-and-the-exit), a sub-account's claim is paid to its
address. Anyone can then deploy the sub-account's contract there and sweep the USDC to your wallet.

Each sub-account is closed out on its own. One of your sub-accounts can therefore lose more than its
cash, with the house taking the shortfall, while another profits. That is the same as trading from
two wallets.

## Deposits, withdrawals and the exit

Collateral is USDC, held in the vault contract on Arbitrum One. A deposit must be between 10 and
1,000,000,000 USDC. An RPC provider is a service that supplies blockchain data to the trading
server. The trading server reads the chain through several of them. A deposit can be used as margin
once a majority of them report that Arbitrum has confirmed it. The deposit can be withdrawn once its
block is final on Ethereum.

Before an account's first deposit is credited or its first order is accepted, the account must sign
an eligibility declaration. The server screens both the account and the IP address of the client
that sends each declaration, order and withdrawal.

A withdrawal is paid in multiples of 0.000001 USDC, the smallest unit of USDC. The engine rounds the
amount you request down to such a multiple, reserves the rounded amount from your balance, and
leaves the remainder in your balance. The rounded amount must be at least 10 USDC.

The host is the machine that the trading server runs on. The enclave is the protected part of the
trading server. The host cannot read or change the enclave's memory, and the enclave holds the
server's signing keys.

Withdrawals join a public first-in, first-out queue. The engine approves the request at the head of
the queue when the vault holds the USDC to pay it. If the vault holds too little USDC, the request
is approved, and paid, in part.

Once a checkpoint that the vault has accepted includes a withdrawal's approval, the enclave signs an
authorisation for that withdrawal. Anyone can submit that authorisation to the vault within 24
hours. An authorisation that expires unpaid is signed again when its account asks.

Each withdrawal, USDC distribution or MONKEY claim carries a proof. The proof shows that the payment
is owed in the state at one checkpoint, and the payment is proven against that checkpoint. A
withdrawal, a USDC distribution or a MONKEY claim is paid only once the checkpoint that it is proven
against was posted 60 minutes ago. That hour is the checkpoint's challenge window, in which a false
checkpoint can be stopped.

A payment also waits while a challenge holds its checkpoint or an earlier one. Anyone who cannot get
the instructions that a checkpoint covers can make such a challenge. It ends once the trading server
publishes those instructions on chain, and the payment is then made.

If they are not published within the deadline, two hours at launch, the vault refuses the
checkpoint. Payments then wait until a checkpoint of the next operator key is settled, and the
trading server signs each unpaid authorisation again.

Withdrawals and USDC distributions proven against checkpoints younger than a day share a cap. It is
a tenth of the sum of the vault's USDC and the payments already made against young checkpoints in
any 24 hours. A payment past the cap waits until its checkpoint is a day old, and is then paid
whatever its size.

The payment's authorisation expires minutes after that. The authorisation was signed once the block
that posted its checkpoint was final on Ethereum, and it is valid for 24 hours. Once it has expired,
the account asks for it to be signed again.

The new authorisation is proven against the same checkpoint. The exception is when the trading
server has restarted since, or another operator has taken over, as
[Changes to the rules](#changes-to-the-rules) describes. The new authorisation is then proven
against a newer checkpoint.

Such a payment waits until the newer checkpoint's 60-minute challenge window ends. A payment past
the cap also waits until that checkpoint is a day old.

An authorisation can also expire before its checkpoint is a day old, as it can when the chain's
clock runs ahead. The authorisation is then signed again in the same way, and paid. The account's
payouts endpoint, `GET /v1/accounts/{address}/payouts`, gives two times for each authorisation. They
are the end of its checkpoint's challenge window, `payable_from`, and the time at which that
checkpoint is a day old, `uncapped_from`.

Withdrawals can also be paused. The vault's governance is a multisig that acts through a timelock, a
contract that carries out each of the multisig's decisions at least three days after it is
scheduled. The guardian is the same multisig acting without that delay. Two pauses are possible:

- The guardian can pause withdrawals for seven days. It cannot extend a pause that applies, and the
  vault counts each guardian pause.
- The timelock can pause withdrawals with no end, until it lifts the pause. Lifting it also ends a
  guardian pause. By pausing withdrawals itself, the timelock can hold them past a guardian pause's
  end.

A pause stops withdrawals and USDC distribution claims. It does not stop deposits, MONKEY claims or
the exit, although the timelock can pause deposits separately. A withdrawal submitted during a pause
is rejected, and the vault does not mark it as paid.

An authorisation signed before a pause can therefore still be submitted once the pause ends, while
it is valid. A pause does not extend its 24 hours. From the first block that shows a pause, the
trading server signs no authorisation. It signs again only once a final block shows that the pause
has ended.

An authorisation that expires during the pause is signed again when its account asks, once the pause
has ended. The new authorisation is valid for 24 hours from its signing.

If the enclave stops posting checkpoints, the vault stops accepting deposits after one day. Once the
latest checkpoint past its challenge window was posted 14 days ago, anyone can start the vault's
exit. The exit takes the latest checkpoint past its challenge window, unless a challenge holds that
checkpoint or an earlier one. It then takes the latest checkpoint before the first one held.

Each account then has 30 days to register the amount that it is owed in the checkpoint's state. That
amount includes its equity at the checkpoint's prices and any unpaid withdrawals. The vault then
pays every claim in proportion to the USDC it holds.

`engine exit-proof` builds an account's claim from the public log, the record of every instruction
that the trading server has processed. The log's archive, a public storage bucket, holds that log up
to the vault's latest checkpoint, even with no server running.

## MONKEY and staking

MONKEY is a token. It is minted when an account claims it, with a proof against one of the vault's
checkpoints. A reward period lasts ten minutes. At the end of each reward period, a fixed amount of
MONKEY is shared among the traders who realised a loss in that period. Each trader's share is in
proportion to the size of their losses. The amount is 100,000 MONKEY at launch, and it halves every
182.5 days.

Staked MONKEY earns a share of the house's net asset value above a reserve of $30.5 million. The
share is paid in USDC at the end of each day, to the extent that the house's cash covers it.
Unstaking takes 28 days. MONKEY is claimed from the MONKEY minter, the contract that mints MONKEY.
USDC distributions are claimed from the vault. Each claim is proven against one of the vault's
checkpoints.

The launch vault is the vault that takes deposits from launch. It recognises a set of dispute
contracts. A dispute contract settles a challenge to the trading server's work. A dispute that these
contracts settle can slash a staker's stake. A slash takes some or all of the stake as a penalty.
The slash can include MONKEY that the staker has asked to unstake and that is still in its 28-day
wait.

An operator's self-bond is the MONKEY that the operator stakes on itself as a candidate for
election. Under the same contracts, a proven fault of an operator slashes the operator's self-bond.
Slashed stake earns nothing from the next day's distribution onward.

Each day's distribution first pays the bug bounty awards that a vote has approved, oldest first. At
launch, awards take at most 5% of the day's distribution, and at most 50,000 USDC. If a day's
distribution does not pay an award in full, the rest is paid on the following days, before any later
award.

The stakers and the operator share what the awards leave. No award is paid on a day that distributes
nothing. The [security model](security-model.md#monkey-staking-and-distributions) sets out the
awards and how they are approved.

## Binary options

A binary option is a yes or no bet on where BTC-USD or ETH-USD settles at a set time. The strike
price is the level that the bet is about. Each binary market covers one strike price at one expiry,
and this page calls each such market a strike. A strike is named for its underlying market, its
expiry and its strike price, such as `BTC-USD-20261021-D-100000`.

A yes contract pays 1 USD if the average reference price at expiry is at or above the strike price.
A no contract pays 1 USD if that average is below it. The most you can lose is the price you pay.

Most of the values in this section are proposed. They come from a calibration study, and they are
not yet confirmed. The expiry times, the rule that nothing trades from the cut-off, and the rule
that voids an expiry's bets are decided.

- **Expiries.** The engine lists a daily ladder of strikes for 08:00 UTC each day, and a weekly
  ladder for 08:00 UTC each Friday. It sets each ladder from the underlying's reference price and a
  volatility level that the operator sets.
- **Ladders.** The volatility level gives the standard deviation of the underlying's price over the
  bet's life. A ladder's strikes reach a proposed two and a half standard deviations either side of
  the reference price. The strikes are a proposed half a standard deviation apart, rounded to the
  round numbers that the market uses. A ladder is fixed once it is listed.
- **Buying and selling.** You trade with a market order for a whole number of contracts, at least
  one. A buy, at the strike's ask, opens or adds to a yes holding, or reduces a no holding. A sale
  opens or adds to a no holding, at 1 USD less the yes bid, or reduces a yes holding.
- **Closing first.** An order never turns a yes holding into a no holding, or a no holding into a
  yes holding. Close what you hold first.
- **Costs.** The price you pay leaves your cash at once. A binary needs no margin, charges no
  financing and no fee, and cannot carry a stop or take profit. Its price and its payout are the
  whole cost and the whole return.
- **Prices.** A yes contract's price is the chance that the reference price settles at or above the
  strike price. The engine calculates that chance from the reference price, the volatility level and
  the time left.
- **Price floor.** The price is kept at least a floor away from 0 USD and from 1 USD. The floor is
  smaller for a strike price further from the reference price.
- **Spread.** The ask and the bid lie half the spread either side of the price, in proposed steps of
  0.1 cent. The spread is at least a proposed 3.5 cents, or twice the change in price that a small
  move in the reference price would make, whichever is more. A strike whose quote would need a
  spread over a proposed 20 cents rejects every order.
- **Prices of no contracts.** A no contract's bid is 1 USD less the yes ask, and its ask is 1 USD
  less the yes bid. `GET /v1/binaries` shows every strike's prices.
- **Selling back.** You can sell a contract back before the cut-off at the bid, or a no contract at
  1 USD less the yes ask, whatever you paid. A sale can therefore pay less than you paid.
- **The cut-off.** From a proposed 45 minutes before expiry, nothing trades in the expiry's strikes
  until they settle.
- **Settlement.** A bet settles at the average of the underlying's reference price over its
  settlement window, the last minutes before expiry. The window is a proposed 30 minutes. The
  average is time-weighted, so each reference price counts for as long as it held.
- **Payment.** Each winning contract pays 1 USD into your cash on the trading server's first tick
  after the expiry, or within a few ticks. A tick is a step of scheduled work, such as settlement,
  that the server runs four times a second. On each tick, the server pays at most 50,000 holdings,
  in order of strike and then of account. Prices and orders are handled between ticks.
- **Before payment.** Until your holding is paid, your account still shows it, with its contracts,
  what you paid and what it pays if it wins. Your account shows no price at which to sell the
  holding back. The strike stays in the list of binaries, past its cut-off. Once paid, the holding
  is gone and the payout is in your cash.
- **A missing reference price.** If the reference price is missing for up to a sixth of the window,
  the average changes slightly. A sixth of the proposed 30-minute window is 5 minutes. If the
  reference price is missing for longer, every bet on the expiry is void, and each holder is
  refunded what they paid.
- **The reference price's availability.** Settlement is a deterministic result of the log, and of
  the prices that the price feeds delivered. **The host controls when the price feeds reach the
  trading server, so the host can leave the reference price missing for part of the window.**
- **The volatility level.** The operator sets each underlying's 30-day volatility level. The
  operator can set a new level at most once every 5 seconds. The table gives each underlying's
  proposed limits on its level. The limits are the level's range, and the most that the level can
  move in a minute and in an hour. The last limit is how long a level can be used after the operator
  sets it.

| Underlying | Range, volatility points | Move over a minute, points | Move over an hour, points | Usable for |
| --- | --- | --- | --- | --- |
| BTC-USD | 10 to 175, proposed | 0.75, proposed | 6.5, proposed | 10 minutes, proposed |
| ETH-USD | 10 to 225, proposed | 0.75, proposed | 7.5, proposed | 15 minutes, proposed |

- **The level's age.** Once a level is older than the time that the table gives, every strike on the
  underlying rejects every order.
- **A level that is not current.** A level is not current when the underlying has none, or when its
  level is older than the time that the table gives. No ladder is listed on an underlying without a
  current level. Trading resumes when the operator sets a new level. Settlement is not affected by
  an old level.
- **A strike's loss.** The most that the house stands to lose is capped. For each side, the loss is
  1 USD for each of the side's contracts, less the prices that the side's holders paid for them. A
  strike's loss is the larger of the two sides' amounts. A holder who sells back therefore cannot
  raise it.
- **An expiry's worst settlement.** All of an expiry's strikes settle at the same settlement price.
  The worst settlement is the largest total loss across the expiry's strikes, at any settlement
  price.
- **Caps.** The table gives the proposed caps, as shares of the house's net asset value, and each
  strike's proposed contract limit for one side.

| Expiry | Strike's loss, BTC-USD | Strike's loss, ETH-USD | Worst settlement, BTC-USD | Worst settlement, ETH-USD | Contract limit for one side, BTC-USD | Contract limit for one side, ETH-USD |
| --- | --- | --- | --- | --- | --- | --- |
| Daily | 1.536% | 1.526% | 1.152% | 1.144% | 130,000 | 130,000 |
| Weekly | 2.255% | 2.139% | 1.691% | 1.604% | 740,000 | 410,000 |

- **Checks.** Every order is checked, including a sale back. An order is rejected only when
  executing it would raise one of these measures past its cap. A sale back does not raise them, so a
  holder can always leave. `GET /v1/binaries` shows how many more contracts each side of a strike
  can accept.
- **Reduce-only.** The market, its underlying or every market can be made reduce-only. While any of
  these is reduce-only, the strike accepts only orders that reduce a holding. New bets stop, and
  sales back continue.
- **Close-outs.** When an account is closed out, the bets it holds are sold back at the quote before
  any debt is written off. A bet whose cut-off has passed waits for settlement. Its payout then pays
  the debt first.
- **The exit.** If the vault's exit is ever started, a bet you hold is paid at the yes price's mid.
  That is the yes price for a yes contract, and 1 USD less it for a no contract. The mid is half the
  spread above what selling the bet back would pay.
- **An expired bet in the exit.** A bet whose expiry has passed is paid what it wins once the
  trading server has started settling after the expiry. That is 1 USD for a winning contract and
  nothing for a losing one. Before settlement starts, the bet is paid at its last mid. When the
  expiry is void, the bet is also paid at its last mid.
- **Terms.** The caps, spreads, ladders and volatility limits move only after a notice of at least
  seven days or a vote. A lowered cap or contract limit may take effect at once. A change applies to
  ladders listed after it, and a ladder keeps the pricing model it was listed with.

## Senior notes

Senior notes lend USDC to the house for a coupon. They are for anyone, trader or not, who wants a
fixed return rather than a share of the house's profit, which belongs to MONKEY's stakers.

The coupon is a yearly rate of 6% at launch. Your volume tier raises it by a coupon boost, which is
a share of the coupon itself. At tier 3, for example, the coupon is 6% times 1.0289, about 6.17% a
year. This boost is separate from the tier's MONKEY weighting.

| Tier | Coupon boost |
| --- | --- |
| 0 | None |
| 1 | 0.01% |
| 2 | 0.28% |
| 3 | 2.89% |

- **Subscribing.** You move cash you could withdraw into notes, at least 10 USD at a time. Your
  holding is a claim in USD. It is not margin, and your account's equity leaves it out. Subscribing
  is rejected until staking has been set up, because the coupon is added at the end of each staking
  period, which is a day.
- **When the coupon is added.** The coupon is added to your claim at the end of each staking period,
  at the boost of the tier you hold then. The coupon is owed before anything is distributed to
  stakers, the operator or bug bounty awards.
- **Losses.** Your notes lose value only once the house's own equity is gone. That equity is the
  house's net asset value less what the notes are worth. Neither counts a deposit of the house's
  own that the chain has not finalised. The notes then share what is left of the
  house's net asset value in proportion to their claims, and recover with it.
- **Capacity.** The notes' claims can be at most k times the house's own equity, where k is a
  multiple that a vote sets. The notes are closed at launch, because k is zero until a vote raises
  it.
- **Equity that counts.** When the house's own equity is at or above the stakers' reserve of $30.5
  million, all of it counts. When it is below the reserve, it counts only as far as donated capital
  covers it.
  Donated capital is capital given to the house, with no claim on it, since the notes started.
- **Redeeming.** You can queue part or all of your claim, one request at a time. You cannot
  subscribe again until the request is paid. A request falls due 28 days after you make it, which is
  the redemption notice. A request never falls due before the request queued ahead of it.
- **Redemption value.** A due redemption is paid into your cash at the notes' value on the day it is
  paid. Requests are paid in the order they were made, while the house's cash covers them,
  not counting its deposits that the chain has not finalised.
- **Redeeming everything.** Asking for at least your claim as shown redeems all of it, with the
  coupon that it earns while it waits. Coupon that has not been added to your claim by the time
  the redemption is paid is not paid.
- **Terms.** Only a vote of the rotation set changes the coupon, the coupon boosts, k, the
  redemption notice or the cut notice. The cut notice is the wait before a change that is worse for
  holders takes effect. The rotation set is the group of elected operators from whom each day's
  operator is drawn. Each member's vote is weighted by the MONKEY staked with it, and the vote acts
  within limits that the current [protocol version](#changes-to-the-rules) sets.
- **Changes that hurt holders.** While anyone holds notes, a change that is worse for holders takes
  effect only after the cut notice, which is 56 days at launch. The cut notice is always longer than
  the redemption notice.
- **Queued requests.** While anyone holds notes, a change that is worse for holders also takes
  effect no earlier than the due date of the last queued request. You can therefore redeem before
  the change applies.
- **The exit.** The vault's exit pays your notes at their value in the exit's checkpoint, with your
  other claims.

## Changes to the rules

The operator lists markets, publishes benchmark interest rates, schedules dividends and share
splits, and can suspend new positions in one market or in all of them. No operator action can
prevent you from reducing or closing a position in a market that is open and has a price. Every
operator action is a signed instruction in the public log.

At most 256 markets other than binary strikes can be listed, and a listing that would pass that
number is refused. Every knock-out counts, and so does every option series. An option series is a
market whose price is that of an option on another market. The launch lists 102 markets, which are 34
markets and the bull and bear knock-out of each. The engine lists binary strikes itself, and at most
2,000 of them can be listed at a time.

The following settings can change only after seven days' public notice:

- the profit fee, spreads, margins, financing markups, stress settings, volume tiers and weekend
  margins;
- each market's minimum venues, quote age and divergence limit;
- the venues that each market takes quotes from;
- the futures contracts that a market rolls through.

A notice can be used only in the seven days after the time at which it takes effect. After that, the
change needs a new notice. A market where positions are open always keeps the rules under which its
venues can price it.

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
for each security advisory, the published record of one finding. Only such a vote can move the cap
on what awards take, to between 5% and 20% of a day's distribution and between 50,000 and 250,000
USDC.

A vote can also impose a restriction that tightens a setting at once. The restriction lapses at the
end of a lifetime that the log records. That lifetime is at most seven days. Passing the same
proposal again renews the restriction.

Each change to the rules takes effect as a new protocol version, which the log records. Anyone can
replay the log, running its instructions again to check the results. An old log therefore replays
under the rules that applied when it was written. The
[version list](../crates/core/src/protocol/versions.rs) describes what each version changed.

---
title: Products
description: The markets you can trade, their trading hours, and the order types and instruments that Monkey Trading offers.
---

This page lists the markets and order types. Holiday closures override the regular trading hours
below.

## Markets

You can trade 34 underlying markets, each with a bull and a bear knock-out. USD-JPY, JP225 and their
knock-outs are quoted in yen, and their profit and loss convert at the trading server's own USD-JPY
price. JP225 has no price while USD-JPY has none. The other markets are quoted in US dollars.

| Class | Markets | Regular trading hours |
| --- | --- | --- |
| Crypto | BTC-USD, ETH-USD, SOL-USD | Always open |
| Foreign exchange | EUR-USD, GBP-USD, USD-JPY, AUD-USD | Sunday 17:00 to Friday 17:00, New York time |
| Indices | US500, US100, US30 | Sunday 17:00 to Friday 16:00, US Central time, with a daily break from 16:00 to 17:00 |
| Indices | JP225 | Weekdays 08:45 to 15:45 and 17:00 to 06:00 the next day, Tokyo time |
| Commodities | XAU-USD, XAG-USD, WTI | Sunday 17:00 to Friday 16:00, US Central time, with a daily break from 16:00 to 17:00 |
| Shares | 20 US shares, from AAPL to ORCL | 09:30 to 16:00 New York time on weekdays, excluding US market holidays, with a 13:00 close on some days around holidays |

The [Price sources](/how-it-works/launch-values/#price-sources) table names each market's sources.

## Order types

Besides market, limit and stop orders, you can use the following.

- **Take profit and stop loss.** Either level closes your whole position when the price at which
  your position would close, including the spread, reaches the level. A take profit executes at its
  level or better. A stop loss executes at the prevailing price, which may be worse than its level.
  [The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#take-profit-and-stop-loss)
  give the distances.
- **Trailing stop.** A trailing stop is a stop loss that follows the price. For a long position, it
  stands a set distance below the highest price since you set it. The distance is at least the
  market's minimum level distance and at most 50%.
- **Guaranteed stop.** A guaranteed stop is a stop loss that closes at exactly its level, with no
  spread, even if the market has gapped past it. You pay a premium only if it closes the position.
- **One-cancels-other.** This is a pair of limit or stop orders in one market, on one request. When
  one executes or is cancelled, the trading server cancels the other.
- **Multi-leg order.** This is one request that trades two to ten markets. Every leg executes, or
  none does.

## Knock-outs

Each market has a bull and a bear knock-out, named with `-BULL` or `-BEAR` after its symbol. A bull
gains when the price rises, and a bear gains when it falls.

You choose a level when you buy. When the price at which your position would close, including the
spread, reaches the level, the position closes at exactly that level with no spread.

The most you can lose is the margin held plus the premium, which you pay only when the level is
reached. Daily financing is charged on top.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#knock-outs)
give the detail.

## Binary options

A binary option is a yes or no bet on whether BTC-USD or ETH-USD settles at or above a strike price.
A daily ladder of strikes expires at 08:00 UTC each day, and a weekly ladder at 08:00 UTC each
Friday.

A winning contract pays 1 USD, and the most you can lose is the price you pay. Binary options need
no margin and charge no fee. Nothing trades in a proposed final 45 minutes before expiry. The bet
settles at the average price over a proposed final 30 minutes. If the price is missing for more than
a proposed 5 of those minutes, the expiry is void and holders are refunded what they paid.

[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#binary-options)
cover binary options in full.

---
title: Trades and pricing
description: How a market's price forms, when a market has no price, and how market, limit and stop orders execute.
---

This page explains prices and order execution.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#prices)
give the exceptions.

## How a price forms

Each market has a reference price, which the trading server calculates from the sources in the
[Price sources](/how-it-works/launch-values/#price-sources) table. A source's mid price is the
midpoint of its bid and offer. The reference price is the median of the mid prices that the market's
sources have quoted within the last second.

A market has a price only while three conditions all hold. First, enough of its sources have quoted
within the last second. Second, their quotes agree to within the market's divergence limit. Third,
its exchange is open. A divergence limit is measured in basis points (bps), hundredths of a percent.

| Markets | Sources required | Divergence limit |
| --- | --- | --- |
| Crypto | 2 | 25 bps |
| Foreign exchange | 1 | 5 bps |
| Indices, commodities and shares | 1 | 10 bps |

Index and commodity prices come from the front futures contract. A roll onto the next contract adds
the price gap between the two contracts, so the price does not jump.

## When a market has no price

While any of the three conditions fails, the market has no price and no order in it executes. A
futures contract can also stop quoting before its roll gap is measured. Pricing resumes if it quotes
again.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#prices)
give the fallback roll.

## Orders

Every order executes against the house, the account that takes the other side of every trade. In
general, a buy executes at the reference price plus a spread, and a sell at the reference price less
a spread. [Products](/how-it-works/products/) covers guaranteed stops and knock-outs.
[Spreads and fees](/how-it-works/spreads-and-fees/) explains the spread.

- **Market order.** It executes now. You name the price you were quoted, and the trading server
  rejects the order if its execution price is worse by more than your maximum slippage.
- **Limit order.** It executes once its execution price, including the spread, reaches your limit or
  better.
- **Stop order.** It executes at the prevailing price once the reference price reaches your stop.
  The prevailing price may be worse than your stop if the market gaps.

You can set a lower maximum slippage.

| Asset class | Maximum slippage |
| --- | --- |
| Crypto | 25 bps |
| Foreign exchange | 5 bps |
| Indices and commodities | 10 bps |
| Shares | 15 bps |

## Working orders

An order that waits for its price is a working order. Your volume tier sets how many working orders
you can have at once, from 25 at tier 0 to 250 at tier 3. A position with take profit or stop loss
levels counts as one. Orders already placed remain if your tier falls.


While a market is closed, its working orders wait. The reopening price then triggers them in the
usual way.

## Pre-open window and rollbacks

A market with trading hours has a five-minute pre-open window before each opening. In the window you
can place and cancel orders, but nothing executes. The waiting orders that the reopening price
reaches then execute at that price, adjusted by the spread. A waiting market order has no slippage
check.

A rollback returns the trading server to an earlier recorded state, such as a checkpoint. A
checkpoint is a signed fingerprint of the trading server's state. **Every trade and request in the
rolled-back span is undone.** After a rollback, each contract-for-difference market has a 30-minute window.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#pre-open-window-and-reopening)
give the order of executions.

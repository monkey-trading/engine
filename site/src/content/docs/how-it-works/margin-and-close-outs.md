---
title: Margin and close-outs
description: How margin, offset groups and the close-out level protect the house, what happens across market closures, and who bears a negative balance.
---

Margin is the collateral that your open positions require. Your equity is your balance plus your
positions' profit or loss. The house is the account that takes the other side of every trade.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#margin-and-close-out)
give the exceptions.

## Margin bands

Each underlying market's margin is a percentage of position value that rises in bands as the
position grows. A knock-out market has one 0.01% band and holds the most the position can lose as
margin. [Products](/how-it-works/products/) covers them.

| Markets | Margin |
| --- | --- |
| BTC-USD, ETH-USD | 1% to $2M, 2% to $10M, 5% above |
| SOL-USD | 10% to $1M, 20% above |
| Foreign exchange | 0.5% to $5M, 1% to $25M, 3% above |
| Indices | 0.5% to $5M, 1% to $25M, 5% above |
| Commodities | 1% to $2M, 5% above |
| Shares | 10% to $500k, 20% to $2M, 50% above |

## The initial requirement

The initial requirement is the margin that your equity must cover after you open or increase a
position, or make a withdrawal. Your volume tier takes a discount off each band: 5% at tier 1, 10%
at tier 2 and 15% at tier 3. [Financing and volume tiers](/how-it-works/financing-and-volume-tiers/)
explains tiers.

A basis point is one hundredth of a percent. Each discounted band rounds up to a whole basis point.
For example, 0.50% at tier 1 becomes 0.48%.

## Offset groups

Markets that move together form offset groups, where positions can offset each other. The matched
part of a long and a short position receives a credit that reduces its margin. The credit never
removes the group's floor share of the matched margin. Unmatched exposure keeps its full margin.

| Group | Markets | Floor share |
| --- | --- | --- |
| Foreign exchange | EUR-USD, GBP-USD, AUD-USD | 70% |
| Metals | XAU-USD, XAG-USD | 80% |
| US indices | US500, US100, US30 | 70% |

Your portfolio requirement is the margin of all your positions, less every group's credit. Closing
one position of a hedge gives up the credit, so a reducing order can be rejected if it raises your
requirement.

## The close-out level

The close-out level is **50%** of your portfolio requirement, at each market's own bands with no
tier discount. If your equity falls below it, the trading server closes one position or offset group
at a time. It stops once your equity is back at the close-out level, so it typically closes only
part of your account. Each position is closed at the price adjusted by the spread. A position in a
market that cannot trade waits for a price.

## Market closures

The listed bands do not change with the time of day. **A price can move while its market is closed.
At the reopening, the reopening price may leave your account below its close-out level, or with a
negative balance.** The trading server then closes positions at that price.

## Who bears a negative balance

A negative balance is a balance below zero after losses. [Trading rules: margin and close-out](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#margin-and-close-out) explains who bears it and when the house writes it off.

## Limits on the house

In general, an order that opens or increases a position is rejected if it raises the house's net
exposure in its market past a limit. The same applies to the house's gross exposure in all markets.
Each limit is the larger of a share of the house's net asset value and a fixed floor. The floors
range from $3.16 million to $31.6 million for a market, and the gross limit's floor is $61 million.

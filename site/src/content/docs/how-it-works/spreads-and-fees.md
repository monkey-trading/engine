---
title: Spreads and fees
description: The spread, the stress levels and toxicity add-on that widen it, and the profit fee on winning trades.
---

This page explains what each trade costs: the spread, the add-ons that widen it, and the profit fee.
A basis point (bps) is one hundredth of a percent. [Launch values](/how-it-works/launch-values/)
lists the figures, and [Financing and volume tiers](/how-it-works/financing-and-volume-tiers/)
covers overnight charges.

## The spread

The reference price is the market's price before the spread, as
[Trades and pricing](/how-it-works/trades-and-pricing/) explains. The spread is set in bands of
position value in US dollars. In general, each trade pays each band's rate on the part of the trade
that falls inside that band of your position's value. In most markets each band charges twice the
rate of the band before it.

Your volume tier sets where the first band ends, from a quarter of the listed band at tier 0 to two
and a half times it at tier 3. [Launch values](/how-it-works/launch-values/) lists each market's
first band, and
[the trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#spreads)
list the others.

You pay the spread when a trade opens or increases a position, and again when a trade reduces or
closes one. The part of the spread that depends on position size is the size spread.

The spread on reducing or closing a position stays within the market's closing spread cap, including
the stress and toxicity add-ons. The caps lie between 17 and 35 bps.

## Stress levels

Each market has a stress level that widens its spreads in turbulent conditions. A level rises when a
trigger fires. An automatic level steps down only after five minutes at the current level. The house
is the account that takes the other side of every trade.

| Level | Spread change | Triggers |
| --- | --- | --- |
| 1 | Size spread doubled, 2 bps added | The sources' quotes diverge by more than 60% of the divergence limit, the price moves 0.75% within about a minute, or the house's net exposure in the market reaches 80% of its limit. |
| 2 | Size spread quadrupled, 10 bps added | The same measures reach 95%, 2% and 95%, or the house has lost money to its clients over the last 24 hours. |

[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#stress-levels)
give the exceptions.

## The toxicity add-on

Accounts whose trades keep profiting within seconds pay a wider spread. The trading server measures
the price move in your favour in the five seconds after each trade. It counts recent trades, and
each trade's weight halves every seven days.

The toxicity score is the number of standard errors by which your results exceed chance. A standard
error is the size of the variation that chance alone produces. The add-on starts once at least 20
trades' weight has counted. A score of at least 4 then adds 2 bps to the spread, and a score of at
least 8 adds 5 bps. Close-outs do not count. Quantity that you reverse at the same reference price
within five seconds does not count either.

## The profit fee

The profit fee and financing apply to CFD positions, and binary options pay neither. A losing trade pays no fee. A winning trade pays a share of its profit after the spreads. The share
falls with the holding time, from 100% for a hold of 10 seconds or less to your tier's base rate
after 15 minutes. The base rate is 10% at tiers 0 and 1, 9% at tier 2 and 8% at tier 3.

When you add to a position, the older part counts as at most 15 minutes old.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#profit-fee)
give the detail.

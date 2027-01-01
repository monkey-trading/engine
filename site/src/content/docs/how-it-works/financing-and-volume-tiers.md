---
title: Financing and volume tiers
description: How overnight financing is charged and how your trading volume sets your volume tier.
---

This page explains the financing that open positions pay or receive, and how your trading volume
sets your volume tier. [Spreads and fees](/how-it-works/spreads-and-fees/) covers the other costs.

## Financing

A rollover takes place at 22:00 London time every day. At each rollover, an open position pays or
receives financing for the time since the previous rollover, which is normally one day. A market
whose benchmark rate has never been published accrues no financing.

A long position pays a benchmark interest rate plus the market's markup. A short position receives
the benchmark rate less the markup, and pays the difference when the markup is larger. The markup is
an annual rate: 5% for crypto, 1% for foreign exchange, and 2.5% for indices, commodities and
shares.

For a long position, the annual rate is the benchmark rate plus the markup. For a short position, it
is the markup less the benchmark rate. Each daily charge applies the annual rate to the position's
value at the market's mark and divides it by the market's day count, 360 or 365.
[Launch values](/how-it-works/launch-values/) lists each market's benchmark and markup.

A tier's financing discount is a share of the markup, not of the whole charge.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#financing)
give the benchmark rates.

## Volume tiers

Your volume tier depends on your counted volume over the last 30 UTC days. A new wallet with no
counted volume starts at tier 0. A sub-account uses the tier that its owner's combined volume
reaches.

Volume counts after a delay, and only counted volume reaches a tier.

- Opening volume normally counts once you have held the position for 60 seconds. Several quick
  increases can delay it.
- Closing volume counts five seconds after the trade, for quantity whose opening volume has already
  counted. Quantity closed before its opening volume has counted adds nothing, either when it opens
  or when it closes.
- Some quantity that you close and then reopen within five seconds does not count.
  [Trading rules: volume tiers](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#volume-tiers)
  gives the exact rule.
- A close-out counts at once, for quantity whose opening volume has counted.

Each day counts at most the daily amount that Launch values shows for the tier.
[Launch values](/how-it-works/launch-values/#volume-tiers) lists each tier's volume, spread band,
fee and discounts.
[The trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#volume-tiers)
give the detail.

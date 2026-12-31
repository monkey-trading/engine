---
title: FAQ
description: Short answers to common questions about risk, prices, fees, the operator's powers and how to verify the trading server.
---

This page gives short answers to common questions, each with a link to the detail.

- **Can you lose more than your balance?** Losses can leave your account with a negative balance,
  which is a balance below zero. The house is the account that takes the other side of every trade.
  See
  [Trading rules: margin and close-out](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#margin-and-close-out)
  for who bears a negative balance.

- **What can go wrong while a market is closed?** The price can move while the market is closed. The
  reopening price may leave your equity below the close-out level. The trading server then closes
  positions or offset groups one at a time, at the reopening price adjusted by the spread. It stops
  once your equity is back at the level. See
  [Margin and close-outs](/how-it-works/margin-and-close-outs/).

- **When does a market have no price?** A market has a price only while enough sources have quoted
  and agree. It also needs its exchange to be open. The
  [Price sources](/how-it-works/launch-values/#price-sources) table names each market's sources. See
  [Trades and pricing](/how-it-works/trades-and-pricing/).

- **What are the fees?** A contract for difference pays a spread when you open a position and again
  when you close it. A winning trade also pays a share of its profit, and a position held past 22:00
  London time pays or receives financing. Binary options pay neither the profit share nor
  financing. See [Spreads and fees](/how-it-works/spreads-and-fees/) and
  [Financing and volume tiers](/how-it-works/financing-and-volume-tiers/).

- **Can the operator change the rules?** The operator is the party that runs the trading server. In
  general, changes to fees, spreads, margins and similar settings need seven days' public notice. A
  vote of the elected operators can also tighten some settings at once. See
  [the trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#changes-to-the-rules).

- **Can the operator stop you from closing a position?** In general, no operator action prevents you
  from reducing or closing a position in a market that is open and has a price. The operator can
  make a market reduce-only, in which case reduce-only orders and close-all requests still work. See
  [the trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#changes-to-the-rules).

- **What happens if the trading server stops?** The trading server posts signed fingerprints of its
  state, called checkpoints, to the vault. If it stops posting them for long enough, anyone can
  start the vault's exit, which lets each account recover funds. See
  [Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/).

- **How long does a withdrawal take?** The vault pays a withdrawal only after a challenge window of
  60 minutes has passed on the checkpoint that proves it. Payments can wait longer in some cases.
  See [Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/).

- **How do you verify the trading server?** Replay the public log by running its instructions
  through the published code again, and compare the result with the checkpoints. See
  [Verifying the trading server](https://github.com/monkey-trading/engine/blob/main/docs/verifying.md).

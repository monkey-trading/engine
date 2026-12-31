---
title: What it is
description: What Monkey Trading offers a trader, what you can check for yourself, and how this documentation is organised.
---

Monkey Trading is a platform for trading contracts for difference (CFDs). A contract for difference
lets you take a long or short position on a market's price without owning the asset. You can trade
crypto-assets, currencies, stock indices, commodities and US shares.

## How you trade

Every trade is made against the house. The house is the account that takes the other side of every
trade, so you do not wait for another trader to match your order.

In general, a buy executes at the reference price plus a spread, and a sell executes at the
reference price less a spread. The reference price comes from the sources in the
[Price sources](/how-it-works/launch-values/#price-sources) table.

Your collateral is USDC, which the vault contract on Arbitrum One holds at launch. Margin is shared
across all the positions in your account.
[Margin and close-outs](/how-it-works/margin-and-close-outs/) explains margin, and
[Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/) explains funding.

## What you can check

The house's rules are program code, and that code is public. The following mechanisms let you check
that the trading server follows those rules.

- The trading server publishes every instruction it processes, together with its effects, in a
  public log.
- Anyone can replay the log. Replaying means running its instructions through the published code
  again.
- Replaying lets you check that the recorded trades follow the published rules.
- The code runs inside an enclave, a virtual machine whose memory the host machine can neither read
  nor alter.
- The enclave's processor signs an attestation, a report that identifies the exact code that the
  enclave runs.
- At regular intervals, the enclave signs a checkpoint. A checkpoint records a fingerprint of the
  entire state.
- The enclave posts its checkpoints to the vault. The vault holds a checkpoint for a challenge
  window, a waiting period in which a false checkpoint can be challenged.
- Each withdrawal is approved in a checkpoint. The vault pays the withdrawal only after that
  checkpoint's challenge window has passed.

[Verifying the trading server](https://github.com/monkey-trading/engine/blob/main/docs/verifying.md)
gives each check with its commands.

## Status

Monkey Trading has not launched and holds no real funds. The trading server runs end to end on a
single machine. The enclave image builds and boots on a test host. Handing signing keys from one enclave to
another has not yet been tested on that hardware.

Crypto prices run live from their sources. The other markets' prices are tested against simulated
feeds until the market data subscriptions are in place. The contracts are tested on local chains and
test networks, and no contract is deployed on a main network.

## Where to read next

- [Quick start](/introduction/quick-start/) takes you from a wallet to a first trade.
- [How it works](/how-it-works/trades-and-pricing/) explains prices, orders, costs, margin and
  deposits, and lists the launch values.
- [How it is built](/how-it-is-built/architecture/) is the section on the design of the trading
  server.
- The [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md) lists every
  route of the API.

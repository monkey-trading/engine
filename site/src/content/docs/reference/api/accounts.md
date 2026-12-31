---
title: Accounts
description: The account endpoint with balance, margin, positions and working orders, the stake endpoint, and the previews of an order and a multi-leg order.
---

An account's data is public, because the log it comes from is public. These routes return an account's balance, margin, positions and working orders, and preview what an order would do. None of them needs a signature.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}` | Returns the account's balance, margin, positions and working orders. It answers 404 for an account that has never been credited. |
| GET | `/v1/accounts/{address}/stake` | Returns the `account` and its `staked` amount, the MONKEY stake mirrored for any address, in base units. |
| GET | `/v1/accounts/{address}/preview` | Previews a market order. The parameters are `market`, `side`, `qty`, and optionally `reduce_only` and `level`. |
| GET | `/v1/accounts/{address}/preview/multi` | Previews a multi-leg order. The parameters are `legs`, written `market:side:qty,...`, and optionally `reduce_only`. |

## The account endpoint

Margin is the collateral that an account must hold against its positions. Amounts are in US dollars at current reference prices.

| Field | Meaning |
| --- | --- |
| `balance`, `equity` | The cash, and the cash plus the unrealised profit and loss of the positions. |
| `margin`, `initial_margin`, `maintenance_margin` | The requirement at the market's own bands, the equity that a withdrawal or a trade that adds risk must leave, and the equity below which the account is closed out. |
| `withdrawable`, `max_leverage` | The cash that a withdrawal may take now, and, for each market, the leverage that a position opened now could reach. |
| `positions` | By market, the signed `qty`, positive for long and negative for short, and the average `entry` price. |
| `orders` | By order id, each working order with its market, side, quantity, `kind`, `reduce_only` and `client_id`. |
| `closeouts`, `close_fees` | The estimated price at which each position would be closed out, and the profit fee rate in basis points that closing it now would charge on a profit. |
| `volume`, `toxicity` | The volume tier with its limits, and the toxicity score with the spread that it adds. |
| `levels`, `knock_outs`, `binaries`, `portfolio_margin` | Present when the account holds such levels, knock-out positions or binary options, or when offset groups apply. |

A `closeouts` entry has a `reach`. The value `at` gives the price, `due` means the account is already below its level, and `beyond` means that no estimate was found. The figure is an estimate. See docs/api.md: The account for the search range and every field.

## Previews

A preview answers what an order would do if it were processed next and nothing moved. It uses the same pricing and checks as an order, and leaves out some checks. See docs/api.md: Previewing an order for which. The answer holds `seq`, the `fill` with its price and spread, and the account's `equity` and margins after the fill. It also holds `refused`, which is `null` when the order would execute or wait.

`fill` is `null` when the order cannot be priced or waits for a market's reopening. The margins are then the account's current figures. 

A multi-leg preview prices each leg against the house totals as they stand now, and then checks the margin once. The house is the account that takes the other side of every trade. Execution prices each leg after the earlier legs, so the preview and the order can differ in either direction.

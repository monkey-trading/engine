---
title: Placing orders
description: How a client places and cancels orders and closes positions, with the request body, the order kinds and the events that the answer holds.
---

A client places and cancels orders, and closes positions, by signing a request and posting it to a route below. The request body carries the account, the order and the `auth` object, which [request signing](/reference/api/request-signing/) describes. The trading server records the request in the log and answers with the events that it produced, including events about other accounts that it produced at the same time.

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/orders` | Places an order. |
| POST | `/v1/orders/cancel` | Cancels one working order. The body holds `account`, `order_id` and `auth`. |
| POST | `/v1/orders/cancel-all` | Cancels the account's working orders on one signature and one nonce. |
| POST | `/v1/positions/close-all` | Closes the positions in the markets listed. The body holds `account`, `closes`, optionally `max_slippage_bps`, and `auth`. |

## The order body

| Field | Meaning |
| --- | --- |
| `account`, `client_id`, `market` | The account, a number of the client's choosing that comes back in the events, and the market id. |
| `side`, `qty` | `buy` or `sell`, and the quantity, greater than zero. |
| `kind` | The order kind, as the next table shows. |
| `reduce_only` | Optional. When true, the order may only reduce a position. |
| `take_profit`, `stop_loss`, `trail_bps`, `guaranteed_stop` | Optional levels for the resulting position. [Advanced orders](/reference/api/advanced-orders/) describes them. |
| `auth` | The signature, nonce and expiry. |

| Kind | Behaviour |
| --- | --- |
| `{"kind": "market", "quoted": "…"}` | Executes now at the current price. The `quoted` price is the price the client was shown, and an optional `max_slippage_bps` tightens the market's own slippage limit. A market order that waits in a pre-open window is not checked against it. |
| `{"kind": "limit", "price": "…"}` | Works until the execution price, including the spread, reaches `price` or better. |
| `{"kind": "stop", "price": "…"}` | Works until the reference price reaches `price`. It is then triggered and executes at the prevailing price. |

An accepted order produces `order_accepted` with its `client_id` and `order_id`, and a `fill` when it executes. A rejected order produces `order_rejected` with its `client_id` and a `reason`. Reasons include `insufficient_margin`, `slippage`, `market_closed` and `no_price`. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#placing-an-order) lists the reasons.

## Cancelling

`/v1/orders/cancel` produces `order_cancelled` with the reason `client`, or `order_rejected` with the reason `unknown_order`. docs/api.md, section Cancelling orders, describes the events that `/v1/orders/cancel-all` produces, including for linked orders.

## Closing positions

Each entry of `closes` holds a `market` and a `quoted` price. An entry runs as a reduce-only market order for the position, in the listed order, with the entry's index as its `client_id`. An entry that cannot execute produces `order_rejected`, and the other entries still run.

A close-all entry closes at most 1,000,000,000 units. A client therefore reads the account again before it assumes that a very large position is closed. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#closing-positions) describes how offset groups affect the margin check.

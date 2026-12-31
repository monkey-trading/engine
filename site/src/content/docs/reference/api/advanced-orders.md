---
title: Advanced orders
description: Linked orders, multi-leg orders, take profit and stop loss levels, guaranteed stops, knock-outs and trailing stops, with the route and parameters of each.
---

Advanced orders extend a single order with a linked pair, several legs, or levels that close a position. A basis point (bps) is one hundredth of one percent.

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/orders/oco` | Places two limit or stop orders in one market, so that a fill or cancel of one cancels the other. |
| POST | `/v1/orders/multi` | Places market orders in two to ten markets, so that all fill or none does. |
| POST | `/v1/positions/levels` | Sets a position's take profit and stop loss. |

Each route takes a signed body, as [placing orders](/reference/api/placing-orders/) describes. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#orders-and-positions) lists the rejections.

## Routes

| Route | Body | Behaviour |
| --- | --- | --- |
| `/v1/orders/oco` | `account`, two `legs`, `auth`. Each leg holds `client_id`, `market`, `side`, `qty`, `kind` and `reduce_only`. | Both legs are placed, or neither. See docs/api.md: Linked orders for how a fill or a cancel of one leg affects the other. |
| `/v1/orders/multi` | `account`, `legs`, optional `reduce_only` and `max_slippage_bps`, `auth`. Each leg holds `market`, `side`, `qty` and `quoted`. | The legs run in the listed order, and the margin is checked once after the last. A rejection produces `multi_order_rejected` with the `leg`, and changes no trading state. |
| `/v1/positions/levels` | `account`, `market`, optional `take_profit`, `stop_loss`, `trail_bps`, `guaranteed_stop`, and `auth`. | The position holds exactly the levels that the request sets. See docs/api.md: Take profit and stop loss for the rejection reasons. A knock-out position allows only a take profit afterwards. |

A multi-leg order takes ten legs at most, and a larger request is rejected with 400. A logged rejection uses the request's nonce, and the order changes no trading state. An order can also attach `take_profit` and `stop_loss` to the position that it leaves.

## Guaranteed stops and knock-outs

A guaranteed stop is a stop loss that executes at its level, with no spread. It is offered by a market whose entry in the markets endpoint shows `guaranteed_stop`. An order can mark one when it is a market order. See [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#guaranteed-stop) for the distance rules, the premium and the rejection `guaranteed_stop_unavailable`.

A knock-out market is a bull or bear market of an underlying market. A trader opens a position with a market order that has `side` `buy`, sets the level as `stop_loss`, and sets `guaranteed_stop` to true. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#knock-outs) gives the rules, and the preview endpoint takes a `level` for such a buy.

## Trailing stops

A trailing stop replaces the stop loss and is set with `trail_bps`, in basis points. For a long position, the stop stands that far below the highest index since it was set, and it moves up as the index makes new highs. For a short position, it stands that far above the lowest index and moves down as the index makes new lows.

The limits on the distance and on the number of trailing stops are in the reference. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#trailing-stops) describes the rest.

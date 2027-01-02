---
title: Executable quotes
description: How a client subscribes to an account's executable quotes on the signed stream and what a quote tells it.
---

An executable quote is a price at which an account's order would be executed now. A client asks for quotes on a signed stream connection, opened with `signed=1` as [the stream](/reference/api/stream/) describes.

## Subscribing

The client names the account by address. The request needs no signature, because account data is public.

```json
{"op": "quotes", "account": "0x…", "markets": [1, 2]}
```

Sending the message again replaces the subscription, and an empty `markets` ends it. The configuration limits the markets in one subscription with `api.quote_max_markets`, which is **4** by default. The server reads quotes at most once every `api.quote_interval`, which is 100 milliseconds by default.

The connection then receives a `quote` message for each market, in signed frames, and a new one when a market's quote changes. A subscription that the server cannot serve receives a `quote_error` message and no quotes.

## The quote message

A `quote` message gives the `market`, whether it is `open` and `reduce_only`, its `mark` and the `toxicity_bps` that the account's toxicity adds to its prices. The `mark` is the market's mark price, which values positions.

`ask` is what a buy pays, and `bid` is what a sell receives. Each is a list of steps by size, called the ladder, with a `qty` and a `price`. See [executable quotes](https://github.com/monkey-trading/engine/blob/main/docs/api.md#executable-quotes) for what a step's price promises.

A step that the account cannot open carries `declined` with a rejection reason such as `insufficient_margin` or `house_capacity`. Margin and house-capacity checks can differ between two steps, so a client previews the exact size of an order that falls between steps.

`close` gives the price of closing the account's position. See [executable quotes](https://github.com/monkey-trading/engine/blob/main/docs/api.md#executable-quotes) for its quantity. When the market has no price, `unavailable` gives the reason and `ask` and `bid` are empty.

## Filling against a quote

An order that sends a step's price as `quoted` is subject to a slippage allowance. See [executable quotes](https://github.com/monkey-trading/engine/blob/main/docs/api.md#executable-quotes) for the allowance and the closing quote. A quote does not guarantee execution, because screening, margin and house-capacity checks still apply. See [placing orders](/reference/api/placing-orders/).

For the ladder rules and the margin cases, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#executable-quotes).

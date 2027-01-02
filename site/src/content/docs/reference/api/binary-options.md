---
title: Binary options
description: How a client lists binary option strikes with GET /v1/binaries and bets on them through the order route.
---

A binary option is a yes or no bet on where an underlying's index settles at an expiry. This page covers the interface. The [trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#binary-options) explain the product.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/binaries` | Lists each underlying's volatility level and its strikes, with prices and capacity. |

## Betting

Each strike is a market of its own, with an `id` from `1073741824` upwards. `GET /v1/markets` leaves strikes out. A bet is a signed market order in whole contracts, sent with `POST /v1/orders` to the strike's market, as [placing orders](/reference/api/placing-orders/) describes.

- A `buy` adds to a yes holding, or reduces a no holding, at the yes ask.
- A `sell` adds to a no holding, or reduces a yes holding, at the yes bid.
- The order's `kind.quoted` is the yes price that the client expects.

A binary accepts market orders only. A fill produces `binary_filled` with the yes `price`, the change in `cash` and the contracts `held`, positive for yes and negative for no. See [binary options](https://github.com/monkey-trading/engine/blob/main/docs/api.md#binary-options) for rejections.

## The binaries endpoint

The answer lists `underlyings`. Each underlying gives its `market`, `symbol`, its operator-set `volatility` level and its `expiries`. Each expiry gives `kind` (`daily` or `weekly`), `expiry_ms`, `cutoff_ms` and its `strikes`.

Each strike gives `market`, `symbol`, `strike`, and `yes` and `no` prices with `bid`, `ask` and `mid` in US dollars. `tradable` says whether the strike trades now. Fields such as prices and `capacity` can be absent. When a strike does not trade, `reason` is `past_cutoff`, `no_level`, `stale_level`, `no_index`, `no_quote` or `reduce_only`. `capacity` gives the whole contracts that a buy of each side may still take.

A client reads each strike's `tradable` and `reason`. See [the API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#binary-options) for which orders a strike accepts when `tradable` is false.

## Settlement

An expiry settles in `tick` commands, which the trading server sequences on a timer. Each tick pays up to **50,000** holders. Each settled strike produces `binary_settled`, and each holder's history lists a `binary_payout`. The [history and proofs](/reference/api/history-and-proofs/) page explains how to prove a payout.

For slippage, cut-off, void settlement and every other rule, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#binary-options).

---
title: Limits and rejections
description: The rate limits, screening, size and connection limits, frozen-server behaviour and browser origin rules that decide whether the server accepts a request.
---

The trading server limits the rate, size and source of requests. A request over a rate limit is usually rejected before it reaches the log. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#limits-and-refusals) gives the settings and the exact rejections.

## Rate limits

The server counts requests in token buckets, and a request over a limit is rejected with 429 and a `Retry-After` header in whole seconds.

| Limit | What it counts |
| --- | --- |
| Per client | Requests from one client address. An IPv6 client counts by its /64 block. |
| Per account | Signed requests for an account that has never been credited, or whose volume tier sets no rate. |
| Per volume tier | Signed requests for a credited account, at its tier's rate. |
| Per account's session keys | Requests that its session keys sign, together. |
| New connections per client | Connections that one client opens. A connection over the limit is closed before the TLS handshake. |

The launch settings set the signed request rates by volume tier. A 429 for a tier gives the tier and its rate in the body.

| Volume tier | Signed requests a second |
| --- | --- |
| 0 | 2 |
| 1 | 5 |
| 2 | 10 |
| 3 | 20 |

## New wallets and screening

A wallet that has never been credited can send a declaration and then session key requests. Separate budgets limit them, and [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#accounts-that-have-never-been-credited) gives the production figures.

The server screens many requests, such as orders, withdrawals and transfers, before they reach the log. It uses the decision of the access source that the configuration sets. A request that waits for the source holds a screening slot. When no slot is free, the server rejects the request with 503 `screening is at capacity`. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#screening) lists the requests screened.

## Size, time and connection limits

The configuration sets the limits on body size, read time, handshake time, open connections and stream subscribers. A body that is too large is rejected with 413, and a body that arrives too slowly with 408. A stream request past the subscriber limit is rejected with 503. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#size-time-and-connection-limits) names each setting.

## A frozen server

Before a deployment moves to a new vault, the operator starts the server with `engine run --frozen`. A frozen server rejects client `POST` and `DELETE` requests with 503. It still answers reads and the stream. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#a-server-frozen-for-a-move) lists what stays open.

## Browser origins

A web page may call the API from an origin that `api.allowed_origins` lists. The list is empty by default. A listed origin may read the `Retry-After` and `X-Engine-*` headers. A stream connection from an unlisted origin is rejected with 403. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#browser-origins) describes preflight requests.

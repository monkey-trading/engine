---
title: Senior notes
description: How a client reads the senior notes' terms and capacity, subscribes with cash and queues a redemption.
---

Outside investors lend USDC to the house in return for a coupon. The house is the account that takes the other side of every trade. A holding is a claim in US dollars that grows by the coupon. The [trading rules](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#senior-notes) give the product's rules.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/notes` | Returns the terms, totals, capacity and redemption queue. |
| POST | `/v1/notes/subscribe` | Moves an account's cash into senior notes. |
| POST | `/v1/notes/redeem` | Queues a redemption of an account's notes. |

## Subscribing and redeeming

Both `POST` routes take `account`, `amount` and `auth`, signed by the account's own key, or by the owner's key for a sub-account. A redemption also takes `whole`. Both routes are screened, and a subscription needs the account's eligibility declaration.

A subscription moves `amount` of the account's withdrawable cash into notes at par. The answer holds `notes_subscribed` with the holding's `claim`.

A redemption queues `amount` of the claim until the redemption notice has run. The answer holds `notes_redemption_queued` with a `ticket` and the time it is `due`. `whole: true` redeems the whole claim, including coupon that accrues while the redemption waits. A client that wants the whole claim sets `whole`.

A request that the trading server rejects produces `notes_rejected` with a reason such as `notes_refused`, `insufficient_funds` or `access`.

## The notes endpoint

`GET /v1/notes` returns the notes as the server's durable state holds them. It gives `terms`, which is `null` before the notes are initialised, and the summed `claims`. It also gives the `value` of a note, `capacity`, `available` and the first **100** queued redemptions in `queue`.

The `terms` object holds `coupon_bps`, `tier_boosts_bps`, `coverage_bps`, `redemption_notice_ms` and `cut_notice_ms`. A basis point (bp) is one hundredth of one percent. The account endpoint shows a holding as `notes`, with its `claim` and `value`.

Only a passed vote of the rotation set changes the terms.

For capacity, valuation and the redemption rules, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#senior-notes).

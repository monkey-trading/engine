---
title: Sub-accounts
description: How an owner opens sub-accounts and moves cash between its own accounts.
---

A wallet, the owner, can open a limited number of sub-accounts. Each sub-account holds its own cash, positions and margin, and shares its owner's standing.

| Method | Path | What it does |
| --- | --- | --- |
| POST | `/v1/sub-accounts` | Opens the owner's next sub-account. |
| POST | `/v1/transfers` | Moves cash between two accounts of one owner. |

## Opening a sub-account

`POST /v1/sub-accounts` takes the owner's `account`, the `index` to open and `auth`, signed by the owner's own key. The index is the owner's next, counting from 0. An owner may open **10** sub-accounts.

The answer is `sub_account_opened` with the new `sub_account` address, or a rejection. See [sub-accounts](https://github.com/monkey-trading/engine/blob/main/docs/api.md#sub-accounts) for the reasons.

A sub-account's address is derived from the owner and the index. The owner's `sub_accounts` field in the account endpoint lists its address once it is open.

## Transfers

`POST /v1/transfers` takes the source `account`, the destination `to`, the `amount` and `auth`. The owner's own key signs it, on the source's nonce. Both accounts belong to the owner.

The amount is normally between **1 USDC** and the source's `withdrawable` cash. The answer is `funds_transferred` and `funds_received`, or a rejection. See [sub-accounts](https://github.com/monkey-trading/engine/blob/main/docs/api.md#sub-accounts).

## Signing and standing

The owner's wallet key signs requests for a sub-account, with the sub-account's address as `account` and the sub-account's own nonce. The [request signing](/reference/api/request-signing/) page describes the signature.

A sub-account's standing is its owner's. Its volume, toxicity score and MONKEY entitlement belong to the owner. A sub-account does not withdraw directly, because the owner moves the cash to its main account first.

Both routes answer 501 while the log records no sub-account factory.

For the rules and errors, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#sub-accounts).

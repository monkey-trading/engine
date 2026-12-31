---
title: Funding an account
description: How a deposit credits an account, and how a client reads a deposit that waits for screening or is held.
---

A client funds an account in USDC through the vault contract, not through the API. The trading server credits the deposit once it has observed it on chain and screened it.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/access/pending/{chain_ref}` | Returns one deposit that waits for screening. |
| GET | `/v1/access/holds/{chain_ref}` | Returns one deposit that screening holds, with the reason. |
| POST | `/v1/dev/deposit` | Credits an account without a chain deposit, on a server with simulated custody. |

## Setting up a new wallet

A new wallet declares its eligibility first, then registers session keys if it wants them, and then deposits. The [admission and session keys](/reference/api/admission-and-session-keys/) page describes the declaration. A deposit made before the declaration waits, and the server screens it again once the declaration is recorded. See [funding an account](https://github.com/monkey-trading/engine/blob/main/docs/api.md#funding-an-account).

Until a deposit credits the account, signed requests for the account are normally rejected with 403 `account has never been credited`.

## Pending and held deposits

A deposit that screening has not cleared stays pending and is not credited. Its `deposit_pending` event gives the reason, for example `eligibility_required`. The server retries pending deposits by itself.

`GET /v1/access/pending/{chain_ref}` returns `account`, `payer`, `amount` and `chain_ref`, the custody reference. A reference that the server does not hold answers 404.

A deposit is held, and not credited, when screening confirms that its account or payer is sanctioned. `GET /v1/access/holds/{chain_ref}` returns the held `deposit` and the `reason`.

## Simulated deposits

A development server uses simulated custody and has no vault. `POST /v1/dev/deposit` takes an unsigned body.

```json
{"account": "0x…", "amount": "1000"}
```

The server screens the deposit and credits the account under a new reference. On the default development configuration, which has no screening source, the deposit stays pending. A server with real custody answers 404.

For eligibility and screening rules, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#funding-an-account).

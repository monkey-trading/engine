---
title: Operator routes
description: The operator's admin route and the standby vouch that a rotation-set member obtains from the operator.
---

The operator runs the trading server. Two routes serve the operator and the operator rotation, and trading clients do not call either.

| Method | Path | What it does |
| --- | --- | --- |
| POST | `/v1/admin` | Applies an administrative command that the operator signed. |
| POST | `/v1/standby/vouch` | Vouches for a rotation-set member's standby key. |

## The admin route

`engine admin` sends administrative commands to `POST /v1/admin`. The body is `{"command": {…}, "auth": {…}}`. The `command` is tagged by `action`, and `auth` holds the operator key's signature over the `AdminRequest` type, with a nonce and an expiry in milliseconds.

The answer lists the command's events, ending in `admin_applied` or `admin_rejected`. See [the API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#operator-routes) for browser access.

A request that the server rejects with a 4xx status does not reach the log. The cases include a command that only the server may issue, a signature that is not the operator's, an expired request and a nonce other than the operator's next.

## The hybrid signature

Once the log records the id of the operator's ML-DSA-65 key, `auth` must also carry `pq`.

```json
"auth": {
  "nonce": 7,
  "expires_at": 1792540800000,
  "signature": "0x…",
  "pq": { "public_key": "…", "signature": "…" }
}
```

The `pq.public_key` is the operator's ML-DSA-65 public key in base64, and `pq.signature` signs the text `engine.hybrid.v1` followed by the digest that `signature` signs. The server checks `signature` first and then `pq`. It rejects a request without a valid `pq` with 401 `invalid signature`.

## What the operator does

The operator lists markets, changes settings and publishes benchmark rates. While rotation is on, votes decide listings and settings. See [operator routes](https://github.com/monkey-trading/engine/blob/main/docs/api.md#operator-routes). It can raise a market's stress level and make markets reduce-only. A reduce-only market still accepts orders but blocks executions that increase a position.

## The standby vouch

`POST /v1/standby/vouch` returns the operator's vouch for a rotation member's standby key. The request gives, among other fields, the `candidate`, the standby `key`, its ML-DSA-65 `pq_public_key`, a `nonce`, an `expiry` and the member's `evidence`, which is its quote.

The answer holds `voucher`, `voucher_pq_public_key`, `vouch`, an ECDSA signature, and `pq_vouch`, an ML-DSA-65 signature. The route answers 404 on a server that does not vouch.

For the full request, the digest and the rotation rules, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#operator-routes).

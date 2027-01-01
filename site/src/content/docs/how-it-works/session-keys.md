---
title: Session keys
description: How a short-lived key in your browser can place and cancel orders for your account without a wallet prompt for each one.
---

This page explains what a session key is and what it can do. A session key is a short-lived key,
usually held in your browser. You register it once with your wallet, and it then signs trading
requests for your account until it expires. This spares you a wallet prompt for every order.

## What a session key can do

A session key can sign these kinds of request:

- orders, including pairs of linked orders and multi-leg orders;
- cancels and cancel-all requests;
- close-all requests;
- take profit and stop loss requests.

A session key cannot move funds. A withdrawal that a session key signs is rejected with the reason
`session_key_scope`.

Only your own wallet key can register or revoke a session key. A key that you register for a
sub-account trades for that sub-account only.

## Registering and revoking

You register a key with `POST /v1/session-keys` and revoke it with `DELETE /v1/session-keys`. A
registration names the session key's address and an expiry time, `expires_at`. The expiry must be in
the future and within **24 hours** of the time at which the trading server processes the
registration.

After a key expires or you revoke it, the trading server rejects its new requests. Orders that the
key placed earlier can stay in the market until they execute or you cancel them. You can cancel them
with your own key.

## Limits

| Limit | Value |
| --- | --- |
| Live session keys per account | 10 |
| New key addresses that an account can introduce at once | 100 |
| Refill of that allowance | One address an hour |

A registration past a limit is rejected with `too_many_session_keys`. Registering an address that
you used before does not spend the allowance. The session keys of an account share one request rate,
which is separate from your own key's rate.

## Signing

Each signed request carries a nonce and an expiry. A nonce is a counter that lets each signature
take effect once. Your key and each session key count nonces separately, and
`GET /v1/accounts/{address}/nonce` returns the next one.

Withdrawal reissues use a different signing format. The API reference describes
[signing requests](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signing-requests)
and [session keys](https://github.com/monkey-trading/engine/blob/main/docs/api.md#session-keys) in
full.

A new wallet signs an eligibility declaration before it registers session keys. See
[Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/).

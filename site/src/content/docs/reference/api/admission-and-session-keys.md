---
title: Admission and session keys
description: The checks that a signed request passes before it reaches the log, the eligibility declaration of a new account, and session key requests.
---

Before a signed request reaches the log, the trading server checks it. A screening rejection is logged for some requests and is a plain error for others, so a client reads [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#screening). A new wallet declares its eligibility first. An account may then authorise session keys, which are short-lived keys that trade for it without a wallet prompt for each order.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}/eligibility` | Returns the declared `class` and `statement`, both `null` before a declaration |
| POST | `/v1/eligibility` | Records an eligibility declaration. The body holds `account`, `class` and `auth`. |
| POST | `/v1/session-keys` | Registers a session key. The body holds `account`, `session_key`, `expires_at` and `auth`. |
| DELETE | `/v1/session-keys` | Revokes a session key. The body holds `account`, `session_key` and `auth`. |

## Admission checks

In general, the trading server checks the signature, the nonce, the expiry, the request rate and, for some requests, screening. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#admission) lists the checks. A request rejected by them does not reach the log.

## Declarations

A new wallet declares first, then registers session keys, and then deposits through the vault. Until a deposit credits the account, other signed requests for it are rejected with 403.

The `class` is `professional` or `eligible_client`. The signed statement is the matching sentence, `I attest that I am a professional client.` or `I attest that I am an eligible client.`

The trading server screens a declaration as it screens an order. It produces `eligibility_attested` when the screening evidence allows it, and `eligibility_rejected` otherwise. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#eligibility-declarations) covers repeat declarations and budgets.

## Session keys

A session key can sign trading requests such as orders, cancels and levels. It cannot move funds, and a withdrawal that it signs is rejected with the reason `session_key_scope`. The account's owner key signs registrations and revocations. See [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#session-keys) for who may sign each request.

| Item | Value |
| --- | --- |
| Live keys per account | 10 |
| Key lifetime | Set by `expires_at`, at most 24 hours ahead |

See [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#session-keys) for the reasons that a registration past a limit produces. The answer to a registration or revocation holds the events `session_key_registered`, `session_key_revoked` or `session_key_rejected`. A revoked or expired key's request is rejected with 401. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#session-keys) gives the details.

---
title: Withdrawals
description: How a client requests a withdrawal, follows the public queue, reads its payouts and authorisations, and asks for an expired authorisation to be signed again.
---

A withdrawal request takes the amount out of the account's cash and joins a public first-in, first-out queue. The queue approves requests as the vault's USDC allows, and the enclave signs an authorisation for each approval. The account then submits the authorisation to the vault to be paid.

| Method | Path | What it does |
| --- | --- | --- |
| POST | `/v1/withdrawals` | Requests a withdrawal. |
| GET | `/v1/withdrawals` | Returns the public queue. |
| GET | `/v1/accounts/{address}/withdrawals` | Returns one account's requests in the queue. |
| GET | `/v1/accounts/{address}/payouts` | Returns an account's unpaid approvals and their authorisations. |
| POST | `/v1/accounts/{address}/withdrawals/{nonce}/reissue` | Asks for an expired authorisation to be signed again. |

## Requesting a withdrawal

`POST /v1/withdrawals` takes `account`, `amount` and `auth`, signed by the account's own key. The amount is normally at least **10 USDC** and at most the account's `withdrawable` cash. A sub-account does not withdraw directly, because its owner withdraws from the main account.

The answer holds `withdrawal_queued` with `requested_seq`, and `withdrawal_approved` with a payout `nonce` for any approval made at once. A request that the trading server rejects produces `withdrawal_rejected` with a reason such as `insufficient_funds` or `below_minimum_withdrawal`.

## The queue and payouts

The two queue routes take `after`, a `requested_seq` from which to continue, and `limit`, from 1 to **200** with a default of 50. They return `queue` and `next`. Each entry holds `account`, `amount`, `remaining`, `requested_seq` and `position`.

`GET /v1/accounts/{address}/payouts` returns the account's unpaid approvals, oldest first, with `limit` and an `after` that is a payout nonce. Each payout holds a `nonce`, an `amount` and `withdrawal`, the latest signed authorisation or `null`. `payable_from` and `uncapped_from` are Unix times in seconds for the vault's challenge window and its cap on young checkpoints.

An authorisation carries an ECDSA `signature` and a base64 `pq_signature`. The client decodes `pq_signature` to bytes before it calls the vault's `withdraw`.

## Timing at the vault

The vault pays an authorisation once its checkpoint's challenge window has passed. The production deployment sets that window to **60 minutes** and caps payments against checkpoints under a day old. See [withdrawals](https://github.com/monkey-trading/engine/blob/main/docs/api.md#withdrawals) for how the cap is calculated. Other holds on a checkpoint, and a withdrawal pause by the guardian or the timelock, can also delay payment.

## Reissuing an authorisation

An authorisation lasts 24 hours. The trading server does not sign an expired one again by itself. The account sends the payout `nonce` to the reissue route with a body holding `replaces_expires_at`, the expiry in Unix seconds of the authorisation to replace, and `signature`, the account's signature. The answer is `{"status": "queued"}` with a flag to resend after a restart.

```json
{ "replaces_expires_at": 1792540800, "signature": "0x…" }
```

For the signature type, errors and edge cases, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#withdrawals).

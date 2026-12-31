---
title: History and proofs
description: The account history with its cursors and kinds, the financing and binary payout proofs, and the proof of an account against a checkpoint.
---

The history index lists an account's events from the public log. The proof routes let a client check a charge, a payout or a balance against a root, which is a hash that commits to many entries. A checkpoint is a signed state root at a given sequence number. None of these routes needs a signature.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}/history` | Returns the account's events, newest first, with `next` and `retained_from_ms`. |
| GET | `/v1/accounts/{address}/financing/{seq}` | Returns the account's charges at the rollovers that the command at `seq` ran, with proofs. |
| GET | `/v1/accounts/{address}/binary-payouts/{seq}` | Returns the account's payouts at the binary strikes that the command paid, with proofs. |
| GET | `/v1/accounts/{address}/proof` | Returns a proof of the account's balance and positions against the latest checkpoint. |

## History

Each event carries a `cursor` written `<seq>:<index>`, a time `ts`, and the event's own fields.

| Parameter | Meaning |
| --- | --- |
| `before`, `after` | Events before or after this cursor. A page's `next` passed as `before` gives the next, older page. |
| `kind` | Events of this `type` only, such as `fill` or `order_rejected`. |
| `limit` | Events per page, from 1 to 200, and 50 by default. |

`retained_from_ms` is where the history begins. The index holds events from that time on, for the period that `history.retention` sets. The production template sets 30 days. The public log and its archive hold older events. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#history) lists the event kinds.

## Financing and binary payouts

A daily rollover that charges at least one account logs one `financing_applied` event. It commits the account charges of the rollover through the root of a tree of its own, which is not a checkpoint's state root. The history lists a `financing` event for each charged position, which the trading server derives from the rollover.

The financing route returns, for each rollover, the `event` position in the log, the time `at`, the `root`, and the account's `proof`. The proof is `null` when the rollover charged the account nothing. A binary settlement works in the same way, and its route returns `settlements` with a `root` and a `proof`.

The server keeps the newest 16 commands that ran a rollover or paid binary holders in memory and stores older ones for the retention period. Both routes answer 404 when the command is not yet durable, charged nothing, or is no longer held. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#financing-charges) describes the proofs.

## Proof of an account

The answer to `/proof` names the checkpoint's `seq` and `root`. It holds the account's leaf, which is its entry in the state, with sibling hashes, and each position with its proof. A client checks `root` against the signed checkpoint at `seq` in the log. It then verifies the proof with `AccountProof::verify` in `engine-core`. An account credited since the latest checkpoint gets 404 until the next checkpoint. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#proof-of-an-account) gives the details.

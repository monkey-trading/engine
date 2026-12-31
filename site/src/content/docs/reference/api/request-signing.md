---
title: Request signing
description: How a client signs a request under EIP-712, with the domain, the auth object, nonces, expiry and the typed data of each route.
---

A request that acts for an account carries a signature of the account, or of a session key that the account has authorised. The trading server checks signatures under EIP-712, the Ethereum standard for signed typed data. Each request also carries a nonce and an expiry.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}/nonce` | Returns `{"next_nonce": <n>}`, the nonce that the address's next signed request carries |

## The domain and the auth object

The domain names the chain and the vault, so a signature for one deployment does not verify on another.

| Domain field | Value |
| --- | --- |
| `name` | `monkeytrading` |
| `version` | `1` |
| `chainId`, `verifyingContract` | The chain id and the vault address of the deployment |

A signed request body carries an `auth` object with these fields.

| Field | Meaning |
| --- | --- |
| `nonce` | The next nonce that applies to the signer. |
| `expires_at` | The latest time at which the server may process the request, as a time in the units that the reference gives. |
| `signature` | The 65-byte secp256k1 signature `r ‖ s ‖ v`, as wallets return it. |

## Nonces and expiry

A wallet-signed request normally carries the next nonce of the account it acts for. A sub-account has its own nonce sequence, although its owner signs. A session key has a sequence of its own. The nonce route answers for any address.

A request with a wrong nonce is rejected with 409, and the answer gives the expected value in `expected`. See docs/api.md: Signing requests for when a rejected request uses its nonce.

The expiry limits how long a holder of a signed request can wait before delivering it. See docs/api.md: Signing requests for the expiry rules, including the exceptions for new wallets and withdrawal authorisations.

## Typed data

Each route signs one EIP-712 type. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#typed-data) lists the fields of each type and how the body maps to them. Amounts are signed as integers in units of 10^-9.

| Route | Type signed |
| --- | --- |
| `POST /v1/orders` | `OrderRequest`, or a variant that carries levels, a trailing stop or a guaranteed stop |
| `POST /v1/orders/oco`, `POST /v1/orders/multi` | `OcoRequest`, `MultiOrderRequest` |
| `POST /v1/orders/cancel`, `POST /v1/orders/cancel-all` | `CancelRequest`, `CancelAllRequest` |
| `POST /v1/positions/close-all`, `POST /v1/positions/levels` | `CloseAllRequest`, `SetPositionLevels` or a variant |
| `POST /v1/eligibility` | `EligibilityRequest` |
| `POST /v1/session-keys`, `DELETE /v1/session-keys` | `RegisterSessionKey`, `RevokeSessionKey` |
| `POST /v1/withdrawals` | `WithdrawalRequest` |
| `POST /v1/sub-accounts`, `POST /v1/transfers` | `OpenSubAccount`, `TransferFunds` |
| `POST /v1/notes/subscribe`, `POST /v1/notes/redeem` | `SubscribeNotes`, `RedeemNotes` |

The repository holds a fixture of typed data and signatures for a test key, `crates/core/tests/fixtures/eip712.json`. The example `crates/core/examples/sign_request.rs` signs a request body.

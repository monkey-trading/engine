---
title: API overview
description: How a client connects to the trading server's REST API, the value formats and errors it meets, and where each route is documented.
---

The trading server provides a REST API under `/v1` and a WebSocket stream at `/v1/stream`. The pages in this section summarise the routes. [The full API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md) covers the edge cases.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/health` | Answers `ok` while the server runs. The answer is not signed. |

## Connecting

The server accepts HTTP/1.1 over TLS 1.3. In the development configuration, the address is `127.0.0.1:8080`. The TLS key is generated inside the enclave, the confidential virtual machine in which the server runs.

The attestation is a report, signed by the processor, that identifies the code the enclave runs and the keys it holds. It includes the hash of the TLS key. A client that must know it talks to the enclave pins that hash. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#connecting) shows a curl command that does so.

A party that holds a certificate the client trusts, such as a proxy that inspects TLS, can read TLS traffic. A client can therefore wrap each request to an encryption key that the attestation identifies. The party then reads neither the request nor its answer. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#wrapped-requests) gives the format. A server with `api.require_wrapped` set rejects an unwrapped request with 403, except on a few routes such as the attestation and health.

## Terms and values

- Each processed instruction becomes a command in a public log. A command has a sequence number, `seq`, starting at 0, and each message in the log has an offset written `<seq>:<index>`.
- A command produces events, which are JSON objects whose `type` gives their name, such as `fill`.
- A nonce is a counter that makes a signed request take effect once.
- Prices, quantities and amounts are decimal strings, such as `"0.5"`. Times are usually milliseconds since the Unix epoch, and [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#values-in-requests-and-answers) lists the exceptions. Rates in most fields ending in `_bps` are basis points, which are hundredths of one percent. Fields ending in `tenth_bps` count tenths of a basis point.

## Errors

A rejected request has a body of the form `{"error": "<message>"}`. The status code gives the kind of rejection. A request that does not parse can get a plain-text error instead, and [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#errors) lists them.

| Status | In general |
| --- | --- |
| 400 | A value is malformed, or the request's expiry has passed. |
| 401, 403 | The signature does not match, or the account may not make this request yet. |
| 404 | The resource does not exist, such as an account that has never been credited. |
| 409 | The nonce is not the next one that applies. |
| 429 | A rate limit applies, and `Retry-After` gives the wait. |
| 503 | The server cannot answer now. |

A request can be rejected before or after it reaches the log, and the two cases differ in whether the nonce is used. docs/api.md, section Errors, has the exact rules. A client reads the events in a 200 answer to learn the outcome.

Routes that return pages say so on their own pages, and return `next` to pass back as the cursor. Other routes, such as the markets endpoint, return one answer.

## Where to read next

- [Request signing](/reference/api/request-signing/) and [admission and session keys](/reference/api/admission-and-session-keys/).
- [Signed answers](/reference/api/signed-answers/), [version 2 answers](/reference/api/signed-answers-v2/) and [limits and rejections](/reference/api/limits-and-refusals/).
- [Markets and prices](/reference/api/markets-and-prices/), [status and benchmarks](/reference/api/status-and-benchmarks/), [accounts](/reference/api/accounts/) and [history and proofs](/reference/api/history-and-proofs/).
- [Placing orders](/reference/api/placing-orders/) and [advanced orders](/reference/api/advanced-orders/).
- [Funding](/reference/api/funding/), [withdrawals](/reference/api/withdrawals/), [sub-accounts](/reference/api/sub-accounts/), [senior notes](/reference/api/senior-notes/), [binary options](/reference/api/binary-options/) and [MONKEY and the exit](/reference/api/monkey-and-exit/).
- [House and operator reads](/reference/api/house-and-operator-reads/), [operator routes](/reference/api/operator-routes/) and [attestation and the archive](/reference/api/attestation-and-archive/).
- [The stream](/reference/api/stream/), [signed frames](/reference/api/signed-frames/) and [executable quotes](/reference/api/executable-quotes/).

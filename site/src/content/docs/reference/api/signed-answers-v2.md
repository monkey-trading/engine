---
title: Signed answers, version 2
description: Version 2 answers identify the history they come from, and this page covers unsigned answers and how a client confirms a rejection.
---

A signed answer is an API answer that carries the enclave's signatures. A request with the header `X-Engine-Version: 2` receives a version 2 answer. It carries the headers of a [version 1 answer](/reference/api/signed-answers/) and identifies the history that it comes from. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#version-2-answers) gives the digest and the details.

## The extra headers

| Header | Content |
| --- | --- |
| `X-Engine-Version` | `2`. |
| `X-Engine-Epoch` | The vault's signer epoch. The vault starts a new signer epoch each time it installs a signing key. |
| `X-Engine-Turn`, `X-Engine-Position` | The daily operator turn that the enclave holds and its position in it, or 0 while no turn runs. |
| `X-Engine-History-Seq` | The sequence number of the log head that the answer identifies. |
| `X-Engine-Prefix` | The cumulative command prefix after the command at that sequence number. |

See [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#version-2-answers) and `crates/wire` for the exact digest and the order of its fields. The command `engine verify-response --answer-version 2` checks a saved answer and prints the history that it identifies.

## What a version 2 answer shows

The enclave's key signed the history that the answer identifies. A checkpoint, log head, answer or frame of the same signer epoch may identify another prefix at the same sequence number. The two then show that the key signed two histories, and anyone can submit the pair to the vault's fault proof contract.

## When an answer is unsigned

The trading server signs its time while that time is trustworthy. It follows signed readings of independent time servers, and it stops signing when the latest reading is too old or the clock has drifted too far from it. A version 2 answer is also unsigned while the server has no log head to identify.

Some answers are produced before the signing step, such as a 429 from the per-client rate limit, a 408 or 413 from reading the body, and a browser's preflight answer. A client treats an unsigned answer on a signed route as no answer.

The stream is separate from HTTP answers. See [signed frames](/reference/api/signed-frames/) for chain points and the `heads=1` exception.

## Confirming a rejection

A signature shows that the enclave sent an answer. It does not show that the request had one delivery. Someone who relays traffic can deliver a copy of a signed request first, and the client's own copy is then rejected, for example with 409. Both answers verify.

Before treating an order, a cancel or a withdrawal as rejected, a client reads the account again under a new challenge, with `GET /v1/accounts/{address}` or `GET /v1/accounts/{address}/withdrawals`. It then checks whether the change took place. A higher next nonce does not show that the request took effect. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#confirming-a-refusal) explains why.

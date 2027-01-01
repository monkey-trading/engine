---
title: Signed answers
description: How the enclave signs API answers, with the challenge, the response headers, the version 1 digest and the command that verifies an answer.
---

The enclave signs the answers under `/v1`, so a client can check that an answer came from the attested enclave and answers the request that the client sent. A signed answer carries an ECDSA signature and an ML-DSA-65 signature. docs/api.md, section Signed answers, says when answers are signed and how to verify them.

The health, attestation, collateral and archive routes are not signed. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signed-answers) gives the full rules.

## The challenge and the headers

A client binds an answer to its request with a challenge, which is 32 random bytes sent as 64 hexadecimal characters in the `X-Engine-Challenge` header. Without the header, the answer is signed under a challenge of 32 zero bytes, which proves its origin but not its freshness. A client verifies against the challenge that it sent.

| Header | Content |
| --- | --- |
| `X-Engine-Signature` | The ECDSA signature over the digest, 65 bytes as `0x` hexadecimal. |
| `X-Engine-Signature-PQ` | The ML-DSA-65 signature over `engine.hybrid.v1` followed by the digest, as base64. It is 3,309 bytes. |
| `X-Engine-Time` | The server's time when it answered, in milliseconds. |
| `X-Engine-Seq` | The sequence number of the last command that the log had stored. |
| `X-Engine-Challenge` | The challenge that the answer is signed under. |

## The digest

Both signatures cover one keccak-256 digest. See [the reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#headers) for the exact inputs and their order. In summary, the inputs are:

| Order | Value |
| --- | --- |
| 1 | The text `engine.response.v1` |
| 2, 3 | The chain id as 8 bytes, and the vault address as 20 bytes |
| 4 | The challenge, 32 bytes |
| 5, 6, 7 | The time and the sequence number as 8 bytes each, and the HTTP status as 2 bytes, all big-endian |
| 8 | SHA-256 of the method, a zero byte, and the path and query as sent |
| 9, 10 | SHA-256 of the request body, and of the answer body as sent |

The ECDSA signature recovers the attestation's `enclave_address`. The ML-DSA-65 signature verifies under the attestation's `pq_public_key`. The attestation names the key, so an answer without the PQ signature is rejected.

## Verifying an answer

The command `engine verify-response` checks a saved answer. It takes the signing key's address, the chain id, the vault, the challenge, the path, and the saved headers and body.

```shell
# Needs CHALLENGE, attestation.json, headers and body saved from an earlier request.
cargo run -p engine-node -- verify-response \
  --signer "$(jq -r .enclave_address attestation.json)" --attestation attestation.json \
  --chain-id 31337 --vault 0x0000000000000000000000000000000000000000 \
  --challenge $CHALLENGE --path /v1/markets --headers headers --body body
```

It prints `verified: status 200, signed by 0x… and ML-DSA key 0x… at <time> ms, log head seq <seq>` on success. For a `POST`, add `--method POST` and `--request-body <file>`. A client takes the address and key from an attestation that it has verified. [Version 2 answers](/reference/api/signed-answers-v2/) also identify a history.

The command needs these inputs. `CHALLENGE` is the challenge that the request sent. `attestation.json` is the saved attestation. `headers` and `body` are the saved answer. The chain id and vault must match the deployment.

---
title: Attestation and the log archive
description: How a client reads the enclave's attestation and its collateral, the log archive and the daily snapshots.
---

The enclave is the confidential virtual machine in which the trading server runs. Its attestation is a report, signed by the processor, that identifies the code the enclave runs and the keys it holds. The enclave does not sign the answers on this page.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/attestation` | Returns the enclave's attestation. |
| GET | `/v1/attestation/collateral` | Returns the processor vendor's certificates and revocation list for the quote. |
| GET | `/v1/archive/{file}` | Returns the log archive's manifest, a completed log segment, or a redirect to the bucket. |
| GET | `/v1/archive/snapshots/{file}` | Returns the snapshots' manifest, a daily snapshot, or a redirect to the bucket. |

## The attestation

`GET /v1/attestation` returns `provider`, `enclave_address`, `config_sha256`, `tls_public_key_sha256`, `pq_public_key`, `bundle`, `report_data` and `quote`. The enclave address is the key that signs checkpoints and withdrawal authorisations. The `pq_public_key` field is the enclave's ML-DSA-65 public key in base64.

The bundle binds the enclave address, the configuration hash, the TLS key hash and the id of the ML-DSA-65 key. The first 32 bytes of the report data are the SHA-256 hash of the bundle.

`engine verify-attestation` checks the quote and these bindings. A simulated quote never verifies.

`GET /v1/attestation/collateral` serves a verifier that cannot reach the vendor. It returns `vcek`, `intermediate`, `root`, `crl` and `fetched_at`. A verifier still checks the chain against a vendor root that it pins itself.

## The log archive

The log is stored in segment files. `GET /v1/archive/manifest.jsonl` returns one JSON line for each completed segment, with `file`, `first_seq`, `last_seq`, `bytes` and `sha256`. `GET /v1/archive/{file}` returns one listed segment as JSON lines. An unlisted file answers 404.

A server with an archive bucket also keeps the log there, in ranges of **10,000** sequence numbers. A listed segment that the host no longer holds answers 308, and the `Location` header names the bucket's object. `engine replay` can read the log from the bucket.

## Daily snapshots

A server configured with `[daily_snapshots]` keeps the engine's state at the first checkpoint that it writes on a UTC day. The server writes one only for days on which it writes checkpoints. `GET /v1/archive/snapshots/manifest.jsonl` lists each snapshot with `file`, `seq`, `index`, `ts`, `root`, `bytes` and `sha256`.

`GET /v1/archive/snapshots/{file}` returns one snapshot as a JSON object. It holds the `engine` state, a `checkpoint`, and the enclave's `signature` and `pq_signature`. `engine replay --snapshots` downloads and checks them.

For the bundle layout, the bucket keys and the snapshot digest, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#attestation-and-the-log-archive).

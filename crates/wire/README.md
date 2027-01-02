<!-- prose-check -->
# engine-wire

The trading server's signed answers and wrapped requests, defined once for the server and every
client that uses them.

The trading server runs inside an enclave, a virtual machine whose memory the host machine can
neither read nor change. The processor signs an attestation, a report of the code that the enclave
runs and the keys that it holds. The enclave's keys sign each API response with both ECDSA and
ML-DSA-65. They sign each frame of a signed stream connection with ECDSA, and the chain of frames
with ML-DSA-65 at chain points.

A bare message is one that the server sends on its own, outside any frame. A chain point is a frame,
or a bare message, that carries an ML-DSA-65 signature over one frame's digest. The signature covers
that frame and every frame before it on the connection.

Trusted time is the time that the server takes from signed Roughtime readings. The server signs the
time of its host's clock only while that clock is within the server's drift limit, `time.max_drift`,
of trusted time. A signed time is therefore accurate to within that limit. Without trusted time, the
server signs no answer and no new frame, as
[When an answer is unsigned](../../docs/api.md#when-an-answer-is-unsigned) describes.

`engine-wire` defines these parts:

- the digests that those signatures cover;
- the hybrid rule, which requires both signatures on a response and chain points on a connection;
- the checks that a client runs on the signatures;
- the wrapping of a request to the enclave's encryption key, and of its answer to the client's key;
- a set of known-answer vectors.

The server uses the crate to sign its answers. `engine verify-response`, `engine verify-frames` and
the [browser verifier](../verify-wasm/README.md) use it to check them. The crate performs no input
or output and needs no async runtime, so it builds for WebAssembly.

## Usage

| Item | Purpose |
| --- | --- |
| `response_digest` | The keccak-256 digest that a response's signature covers. It covers the domain tag `engine.response.v1`, the chain id, the vault, the client's challenge, the server's time and the sequence number of the log's head. It also covers the status, and SHA-256 hashes of the method and path, the request body and the response body. |
| `frame_digest` | The digest that a stream frame's signature covers. It covers the domain tag `engine.frame.v1`, the chain id, the vault, the connection's challenge and opening request, and the previous frame's digest. It also covers the frame's position `n`, the time, and a SHA-256 hash of the message. |
| `Signer` | The identity that must sign a response and a connection's frames. It is the attested enclave address and its ML-DSA-65 key (`Signer::hybrid`). |
| `PqPublicKey` | An ML-DSA-65 public key, built from its 1,952 bytes or from their base64, as the attestation serves it. `key_id` is the key's keccak-256 hash, which the attestation binds. |
| `verify_hybrid` | Checks a hybrid signature over a digest. It checks the ECDSA signature first, then the ML-DSA-65 signature over `engine.hybrid.v1` and the digest. |
| `verify_pq` | Checks the ML-DSA-65 half alone. A caller uses it for an ML-DSA-65 signature that covers several elements, each with an ECDSA signature that the caller checks separately. A stream's chain point is one such signature, and the log's ML-DSA-65 signature over the commands before it is another. |
| `verify_ecdsa` | Checks the ECDSA half alone. A caller uses it for a signature whose ML-DSA-65 half the caller checks separately. A caller also uses it for a key that its protocol binds to no ML-DSA-65 key. |
| `pq_blob::code_hashes` | The on-chain key store expands an ML-DSA-65 key into a blob that the on-chain verifier reads, and keeps the blob's two halves as two contracts. This function gives the bytecode hashes of those halves, which the key store records. The operator schedule is the on-chain contract that sets the order in which operators take their daily turns. A standby key is a key that an operator's enclave seals, and that the schedule can make the vault's signing key. A vouch is a signed endorsement of a standby key, by an attested enclave that holds the vault's signing key or a promotable standby key. The vouch names these hashes. A candidate operator submits the vouch when it registers its standby key. `pq_blob::halves` builds the halves. |
| `verify_response` | Checks a response's `X-Engine-Signature` and `X-Engine-Signature-PQ` against the expected `Signer`. |
| `verify_received` | Checks a response from its status, its `X-Engine-*` header values as received and its body. It rejects a response that lacks a signature, a time, a sequence number or the ML-DSA signature. It also rejects a response that echoes a challenge other than the one sent. |
| `FrameVerifier` | Checks a connection's frames in order, from `n` equal to 0, each at its arrival on the caller's monotonic clock. `confirmed` and `unconfirmed` say which frames a chain point has confirmed. `verify_text` takes a frame's JSON exactly as received. The cases in which it fails the connection are listed below the table. |
| `SignedFrame` | The stream's envelope, `{"v":2,"n":…,"time":…,"msg":"…","sig":"0x…","pq":"…"}`. Only a chain point carries `pq`. |
| `BarePoint` | A chain point that the server sends on its own, over the last frame that it sent, as `{"type":"point","n":…,"pq":"…"}`. It covers frames that were already sent and timed. The server sends one when it loses trusted time, and before a message of `PQ_POINT_BYTES` (64 KiB) or more. `FrameVerifier::confirm_text` checks it. |
| `MAX_HEARTBEAT_INTERVAL_MS` | The longest heartbeat interval that a server runs. A verifier that does not know a deployment's interval assumes this one. |
| `PQ_POINT_INTERVAL_MS`, `PQ_POINT_FRAMES`, `PQ_POINT_BYTES` | How often a server places chain points on message frames. |
| `Connection` | The challenge and opening request that every frame on a connection is bound to. |
| `parse_challenge` | Accepts a challenge of exactly 64 hexadecimal characters, as the server does. |
| `Head` | The history that a version 2 answer or frame names. It holds the signer epoch, the turn and position that the enclave holds, and a log head's sequence number and cumulative command prefix. |
| `response_digest_v2`, `frame_digest_v2` | The version 2 digests, under the tags `engine.response.v2` and `engine.frame.v2`. Each covers the chain id, the vault and the head's fields, then a hash of what the version 1 digest covers besides the deployment. |
| `verify_received_v2` | Checks a version 2 answer, which a client asks for with `X-Engine-Version: 2`. It rejects an answer without the head's headers, so a server cannot answer such a client in version 1. It returns the answer's `inner` hash, which a fault proof takes beside the head. |
| `FrameVerifier::new_v2` | A verifier for a connection opened with `version=2`. It takes only `v: 3` frames that name a `head`. `inner` gives the last frame's inner hash, which a fault proof takes beside the head. |
| `wrap::EncryptionKey` | The enclave's X-Wing encryption key, built from its 1,216 bytes or from their base64, as the attestation serves it. `key_id` is the key's keccak-256 hash, which the attestation binds. |
| `wrap::wrap`, `wrap::ClientEnd` | Wraps a client's first message to the encryption key, with a fresh answer key, under HPKE with X-Wing, HKDF-SHA256 and ChaCha20-Poly1305. The `ClientEnd` wraps the client's later messages and opens the answers in order. |
| `wrap::unwrap`, `wrap::EnclaveEnd` | Opens a client's first message with the enclave's `DecryptionKey`. The `EnclaveEnd` wraps the answers to the client's answer key and opens the client's later messages. |
| `wrap::InnerRequest`, `wrap::InnerAnswer` | The JSON that a wrapped API request and its answer carry: the request as the client would send it unwrapped, and the answer with its status, headers and body. |

`FrameVerifier` fails the connection in these cases:

- a dropped, repeated, reordered or inserted frame;
- a chain point whose ML-DSA signature fails;
- a frame that no chain point has confirmed after the server's heartbeat interval plus
  `PQ_GRACE_MS`, or after `PQ_FRAME_BUDGET` frames.

Call `check` on the caller's own timer as well. It detects a frame that has waited past the time
limit. After any failure, `FrameVerifier` rejects every later frame.

A client checks a response and a stream connection as follows:

```rust
use engine_wire::{
    Connection, Deployment, FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PqPublicKey, Response, Signer, verify_response,
};

let deployment = Deployment { chain_id: 31337, vault: [0; 20] };
let response = Response {
    challenge,          // the 32 bytes this client sent in X-Engine-Challenge
    time_ms,            // X-Engine-Time
    head_seq,           // X-Engine-Seq
    status: 200,
    method: "GET",
    path_and_query: "/v1/markets",
    request_body: b"",  // the body this client sent
    body: &body,
};
// The address and the key from the verified attestation's `enclave_address` and `pq_public_key`.
let signer = Signer::hybrid(attested_address, PqPublicKey::from_base64(&attested_pq_key)?);
verify_response(&signer, &deployment, &response, &signature, Some(&pq_signature))?;

let connection = Connection::new(challenge, "/v1/stream?signed=1&challenge=…"); // as sent
let mut frames = FrameVerifier::new(signer, deployment, connection, MAX_HEARTBEAT_INTERVAL_MS);
frames.verify_text(&text, now_ms)?; // each frame in the order received, at its arrival
frames.check(now_ms)?; // on a timer too, so a silent connection fails at the deadline
let shown_as_final = frames.confirmed(); // the last frame a chain point covered
let resume_after = frames.confirmed_offset(); // `after=` for the next connection, once this one ends
```

A client verifies an answer with the challenge, request and body that it sent, and never with the
challenge that the response echoes. It sends a fresh random challenge with each request or
connection that it relies on.

A log head is a signed record of the log's length and digest. A stream connection opened with
`heads=1` receives each log head bare, outside any frame, as `{"type":"log_head",…}`, because a head
carries its own signature. `FrameVerifier::verify_text` rejects a message that is not a frame, and
then every frame after it. A client therefore reads each message's top-level `type` first:

- a bare chain point goes to `confirm_text`;
- a bare log head is checked by its own signature;
- only frames go to `verify_text`.

The [API reference](../../docs/api.md) gives the rest of what a client does with signed answers:

- [Confirming a refusal](../../docs/api.md#confirming-a-refusal) describes why a client reads the
  account again before it shows a rejection, since a copy of the request may have been executed
  first.
- [Signed frames](../../docs/api.md#signed-frames) describes bare chain points, the log heads that a
  connection with `heads=1` receives, and resuming a connection after `confirmed_offset`.

## Layout

| Module | Contents |
| --- | --- |
| `lib.rs` | The response digest, and the checks of a response |
| `frames` | The stream frames' digest and envelope, chain points and `FrameVerifier` |
| `hybrid` | The hybrid rule, and `Signer` and `PqPublicKey` |
| `pq_blob` | The ML-DSA-65 key blob that the on-chain verifier reads |
| `history` | The version 2 head, its digests and the check of a version 2 answer |
| `wrap` | The encryption key, the wrapping of requests, stream messages and answers, and the JSON a wrapped API request carries |
| `tests/` | The known-answer vectors in `vectors.json` and `wrap_vectors.json` and the tests that replay them, and the ML-DSA-65 known-answer tests. `vectors/v2.rs` makes the version 2 vectors again from the file's keys, and `wrap_vectors.rs` makes the wrap vectors again from their seeds. |

## Testing

```shell
cargo test -p engine-wire
```

The command needs the Rust toolchain that the root README's [Getting it](../../README.md#getting-it)
names. The crate's tests cover these:

- each field that a signature covers, and malformed signatures and challenges;
- frame sequences, and chain points and their deadlines;
- the blob's code hashes, against those of the on-chain expansion;
- the ML-DSA-65 check, against Wycheproof's and NIST ACVP's verification vectors, with libcrux as a
  second implementation;
- the known-answer vectors, which the published development enclave identity signs with
  deterministic ML-DSA-65 signatures. The test signs each vector again and compares the signatures,
  and the browser verifier's [scenario](../verify-wasm/README.md#testing) replays the vectors under
  Node.js;
- wrapping, in which a message opens only under its key and exchange, in order, with every byte
  covered;
- the wrap vectors, which seeded generators make. The test wraps each vector again and compares the
  bytes, and the browser verifier's scenario wraps and opens them under Node.js too.

A property test replaces the ML-DSA-65 check with one that accepts any signature. It shows that an
invalid ECDSA signature still fails the hybrid check.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

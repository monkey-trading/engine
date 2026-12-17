# engine-wire

The definition of the trading server's signed answers, shared by the server and every client that
checks them.

The enclave's keys sign each API response, with ECDSA and with ML-DSA-65, and each frame of a signed
stream connection with ECDSA, the chain of frames with ML-DSA-65 at chain points. `engine-wire`
defines the digests those signatures cover, the hybrid rule that requires both signatures on a
response and chain points on a connection, the checks a client runs on them, and a set of
known-answer vectors. The server uses the crate to sign its answers.
`engine verify-response`, `engine verify-frames` and the
[browser verifier](../verify-wasm/README.md) use it to check them.
The crate performs no input or output and needs no async runtime, so it builds for WebAssembly.

## Usage

| Item | Purpose |
| --- | --- |
| `response_digest` | The keccak-256 digest that a response's signature covers: the domain tag `engine.response.v1`, the chain id, the vault, the client's challenge, the server's time, the sequence number of the log's head, the status, and SHA-256 hashes of the method and path, the request body and the response body |
| `frame_digest` | The digest that a stream frame's signature covers: the domain tag `engine.frame.v1`, the chain id, the vault, the connection's challenge and opening request, the previous frame's digest, the frame's position `n`, the time, and a SHA-256 hash of the message |
| `Signer` | The identity a response and a connection's frames must be signed by: the attested enclave address and its ML-DSA-65 key (`Signer::hybrid`) |
| `PqPublicKey` | An ML-DSA-65 public key, from its 1,952 bytes or their base64 as the attestation serves it; `key_id` is its keccak-256 hash, which the attestation binds |
| `verify_hybrid` | Checks a hybrid signature over a digest: the ECDSA signature first, then the ML-DSA-65 signature over `engine.hybrid.v1` and the digest |
| `verify_pq` | Checks the ML-DSA-65 half alone, for a chain point whose elements each carry an ECDSA signature checked apart, as a log's `pq` seal over the commands before it |
| `verify_ecdsa` | Checks the ECDSA half alone, for a signature whose ML-DSA-65 half its verifier checks apart, or a key its protocol binds to no ML-DSA-65 key |
| `pq_blob::code_hashes` | The code hashes of an ML-DSA-65 key's expanded blob, the two halves the on-chain verifier reads, as the key store records them once it expands the key; a standby key's vouch names them (`pq_blob::halves` builds the halves) |
| `verify_response` | Checks a response's `X-Engine-Signature` and `X-Engine-Signature-PQ` against the signer |
| `verify_received` | Checks a response from its status, its `X-Engine-*` header values as received and its body. It refuses a response that lacks a signature, a time or a sequence number, or the ML-DSA signature, and one that echoes a challenge other than the one sent. |
| `FrameVerifier` | Checks a connection's frames in order from `n` equal to 0, each at its arrival on the caller's monotonic clock, and which of them a chain point has confirmed (`confirmed`, `unconfirmed`). It refuses a dropped, repeated, reordered or inserted frame, a chain point whose ML-DSA signature fails, and an unconfirmed frame still waiting for a chain point after the server's heartbeat interval plus `PQ_GRACE_MS`, or after `PQ_FRAME_BUDGET` frames, which `check` finds on the caller's timer too; then every later frame. `verify_text` takes a frame's JSON exactly as received. |
| `SignedFrame` | The stream's envelope, `{"v":2,"n":…,"time":…,"msg":"…","sig":"0x…","pq":"…"}`, `pq` on a chain point only |
| `BarePoint` | A chain point the server sends bare as its trusted time halts and before a message of `PQ_POINT_BYTES` or more, `{"type":"point","n":…,"pq":"…"}`, over the last frame it sent, which `FrameVerifier::confirm_text` checks |
| `MAX_HEARTBEAT_INTERVAL_MS`, `PQ_POINT_INTERVAL_MS`, `PQ_POINT_FRAMES`, `PQ_POINT_BYTES` | The longest heartbeat interval a server runs, which a verifier that does not know a deployment's assumes, and how often a server places chain points on message frames |
| `Connection` | The challenge and opening request that every frame on a connection is bound to |
| `parse_challenge` | Accepts a challenge of exactly 64 hexadecimal characters, as the server does |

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

After a connection ends, a client resumes it after `confirmed_offset`, the newest log message a chain
point confirmed. It takes what the new connection sends in place of what it showed after that offset,
and treats a resent message that differs from the one it showed as a failed connection.

A client verifies an answer with the challenge, request and body that it sent itself, and never with
the challenge that the response echoes. It sends a fresh random challenge with each request or
connection that it relies on.

A signature binds the bytes of a request and its challenge, but not a single delivery of them.
Whoever relays the traffic can send the server a copy of a request, and the server answers each
copy. A verified refusal of a request that changes state, such as an order or a withdrawal, may
therefore be the answer to a second copy that arrived after the first was executed. Before showing
such a refusal, a client confirms it with a signed read of the account under a fresh challenge, sent
after the refusal arrived. An account's next nonce does not prove that the request was executed,
because a request refused for its expiry also uses its nonce.

The server signs its host's clock only while that clock is within its drift bound of trusted time,
so a signed time is accurate to within that bound. Without trusted time, the server signs nothing.
A stream connection opened with `heads=1` on a server that holds a daily operator turn stays open
then, and receives each log head bare, as `{"type":"log_head",…}` outside any frame, since a head
carries its own signature. When trusted time halts a connection's frames, and before a message of
`PQ_POINT_BYTES` (64 KiB) or more, the server sends a bare chain point over the last frame it sent. `FrameVerifier::verify_text` refuses a message that is not a frame and then
every frame after it, so a client reads each message's top-level `type` first: a bare point goes to
`confirm_text`, a bare head is checked by its own signature, and only frames go to `verify_text`.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | The digests, the envelope, the hybrid rule and the checks, and the ML-DSA-65 key blob the on-chain verifier reads, with unit tests of each field a signature covers, malformed signatures and challenges, frame sequences, chain points and their deadlines, and the blob's code hashes against the on-chain expansion's, and a property test that an ML-DSA check accepting every signature still cannot pass an invalid ECDSA signature |
| `tests/` | The known-answer vectors in `vectors.json`, signed by the published development enclave identity, with deterministic ML-DSA-65 signatures, and the test that replays them and derives each signature again |

## Testing

```shell
cargo test -p engine-wire
```

The browser verifier's scenario replays the same vectors under Node.js, as its
[README](../verify-wasm/README.md#testing) describes.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

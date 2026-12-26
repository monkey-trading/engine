<!-- prose-check -->
# engine-wire

The definition of the trading server's signed answers, shared by the server and every client that
checks them.

The enclave's keys sign each API response with both ECDSA and ML-DSA-65. They sign each frame of a
signed stream connection with ECDSA, and the chain of frames with ML-DSA-65 at chain points. A chain
point is an ML-DSA-65 signature that covers every frame before it.

`engine-wire` defines these parts:

- the digests that those signatures cover;
- the hybrid rule, which requires both signatures on a response and chain points on a connection;
- the checks that a client runs on the signatures;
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
| `verify_pq` | Checks the ML-DSA-65 half alone. It serves a chain point whose elements each carry an ECDSA signature that is checked separately, such as a log's `pq` seal over the commands before it. |
| `verify_ecdsa` | Checks the ECDSA half alone. It serves a signature whose ML-DSA-65 half its verifier checks separately, or a key that its protocol binds to no ML-DSA-65 key. |
| `pq_blob::code_hashes` | The code hashes of an ML-DSA-65 key's expanded blob. The blob is the two halves that the on-chain verifier reads, and the key store records their hashes once it expands the key. A standby key's vouch names these hashes. `pq_blob::halves` builds the halves. |
| `verify_response` | Checks a response's `X-Engine-Signature` and `X-Engine-Signature-PQ` against the signer. |
| `verify_received` | Checks a response from its status, its `X-Engine-*` header values as received and its body. It rejects a response that lacks a signature, a time, a sequence number or the ML-DSA signature. It also rejects a response that echoes a challenge other than the one sent. |
| `FrameVerifier` | Checks a connection's frames in order, from `n` equal to 0, each at its arrival on the caller's monotonic clock. `confirmed` and `unconfirmed` say which frames a chain point has confirmed. `verify_text` takes a frame's JSON exactly as received. The checks that it fails are listed below the table. |
| `SignedFrame` | The stream's envelope, `{"v":2,"n":…,"time":…,"msg":"…","sig":"0x…","pq":"…"}`. Only a chain point carries `pq`. |
| `BarePoint` | A chain point that the server sends on its own, over the last frame that it sent, as `{"type":"point","n":…,"pq":"…"}`. The server sends one when its trusted time halts, and before a message of `PQ_POINT_BYTES` or more. `FrameVerifier::confirm_text` checks it. |
| `MAX_HEARTBEAT_INTERVAL_MS` | The longest heartbeat interval that a server runs. A verifier that does not know a deployment's interval assumes this one. |
| `PQ_POINT_INTERVAL_MS`, `PQ_POINT_FRAMES`, `PQ_POINT_BYTES` | How often a server places chain points on message frames. |
| `Connection` | The challenge and opening request that every frame on a connection is bound to. |
| `parse_challenge` | Accepts a challenge of exactly 64 hexadecimal characters, as the server does. |

`FrameVerifier` fails in these cases:

- a dropped, repeated, reordered or inserted frame;
- a chain point whose ML-DSA signature fails;
- a frame that no chain point has confirmed after the server's heartbeat interval plus
  `PQ_GRACE_MS`;
- a frame that no chain point has confirmed after `PQ_FRAME_BUDGET` frames.

`check` finds the time limit on the caller's timer too. After any failure, `FrameVerifier` rejects
every later frame.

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

After a connection ends, a client resumes it after `confirmed_offset`, the newest log message that a
chain point confirmed. The client takes what the new connection sends in place of what it showed
after that offset. It treats a resent message that differs from the one it showed as a failed
connection.

A client verifies an answer with the challenge, request and body that it sent itself. It never uses
the challenge that the response echoes. It sends a fresh random challenge with each request or
connection that it relies on.

A signature binds the bytes of a request and its challenge, but not a single delivery of them.
Whoever relays the traffic can send the server a copy of a request, and the server answers each
copy. A verified rejection of a request that changes state, such as an order or a withdrawal, may
therefore answer a second copy that arrived after the first was executed.

Before a client shows such a rejection, it confirms it with a signed read of the account under a
fresh challenge, sent after the rejection arrived. An account's next nonce does not prove that the
request was executed, because a request rejected for its expiry also uses its nonce.

The server signs its host's clock only while that clock is within its drift bound of trusted time,
so a signed time is accurate to within that bound. Without trusted time, the server signs nothing.

A server may hold a daily operator turn while trusted time is down. A stream connection opened with
`heads=1` on such a server then stays open. It receives each log head on its own, as
`{"type":"log_head",…}` outside any frame, since a head carries its own signature.

When trusted time halts a connection's frames, the server sends a bare chain point over the last
frame that it sent. It also sends one before a message of `PQ_POINT_BYTES` (64 KiB) or more.
`FrameVerifier::verify_text` rejects a message that is not a frame, and then every frame after it.
A client therefore reads each message's top-level `type` first:

- a bare point goes to `confirm_text`;
- a bare head is checked by its own signature;
- only frames go to `verify_text`.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | The digests, the envelope, the hybrid rule and the checks, and the ML-DSA-65 key blob that the on-chain verifier reads, with their unit tests. A property test shows that an ML-DSA check that accepts every signature still cannot pass an invalid ECDSA signature. |
| `tests/` | The known-answer vectors in `vectors.json`, signed by the published development enclave identity with deterministic ML-DSA-65 signatures, and the test that replays them and derives each signature again. |

The unit tests cover each field that a signature covers, malformed signatures and challenges, frame
sequences, and chain points and their deadlines. They also hold the blob's code hashes to those of
the on-chain expansion.

## Testing

```shell
cargo test -p engine-wire
```

The browser verifier's scenario replays the same vectors under Node.js, as its
[README](../verify-wasm/README.md#testing) describes.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

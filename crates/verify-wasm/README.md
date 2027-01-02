<!-- prose-check -->
# engine-verify-wasm

The attestation and signed-answer checks of the `engine` command-line tools, and the wrapping of
requests to the enclave's encryption key, compiled to WebAssembly for web browsers.

A web page that talks only to the trading server can use this package to check the server for
itself. The server runs inside an enclave, a virtual machine whose memory the host machine can
neither read nor change. The processor signs an attestation of the code that the enclave runs.

The page first verifies the server's attestation against the release manifests that it pins. It then
verifies every signed response and stream frame that it relies on. To keep its requests private from
a party that reads the TLS traffic, the page wraps each one to the encryption key that the verified
attestation identifies.

The checks are the same Rust code that `engine verify-attestation`, `engine verify-response` and
`engine verify-frames` run. That code is [`engine-verify`](../verify/README.md) and
[`engine-wire`](../wire/README.md), built with wasm-bindgen. The page passes bodies and header
values exactly as it received them, and never computes a digest itself.

## Usage

`scripts/build-wasm-verifier.sh` builds the npm package, which a web page imports as
`engine-verify`:

```js
import init, { ExpectedSigner, verifyAttestation, verifyResponse } from 'engine-verify';

await init();
const attested = verifyAttestation(attestationText, [currentRelease, previousRelease], collateralText, Date.now());
const challenge = randomHex(32);
const response = await fetch('/v1/markets', { headers: { 'X-Engine-Challenge': challenge } });
const body = new Uint8Array(await response.arrayBuffer());
const h = (name) => response.headers.get(name);
const expected = new ExpectedSigner(attested.enclaveAddress, attested.pqPublicKey, 31337n, vault, challenge);
verifyResponse(expected, 'GET', '/v1/markets', new Uint8Array(), response.status, h('x-engine-signature'),
  h('x-engine-signature-pq'), h('x-engine-time'), h('x-engine-seq'), h('x-engine-challenge'), body);
```

`randomHex` stands for any source of 32 random bytes in hexadecimal, such as
`crypto.getRandomValues`.

A bare message is one that the server sends on its own, outside any frame. A chain point is a frame,
or a bare message, that carries an ML-DSA-65 signature over one frame's digest. The signature covers
that frame and every frame before it on the connection, as the [wire README](../wire/README.md)
describes.

The package exports the following:

| Export | Purpose |
| --- | --- |
| `verifyAttestation(attestation, manifests, collateral, nowMs, extraRootPem?)` | Checks the `/v1/attestation` JSON against the pinned `release.toml` texts, using the `/v1/attestation/collateral` JSON and the browser's clock. Each manifest is of format 2, which lists the CPU models that a release accepts. The check returns the release, the configuration, the enclave address, its ML-DSA-65 key (`pqPublicKey`, base64) and that key's id (`pqKeyId`). It also returns the TLS key's hash and the validity window (`validFromMs`, `validUntilMs`). A second clock, such as the server's signed time, must fall inside that window. The check rejects a v1 attestation, which binds no ML-DSA key. |
| `verifyMockAttestation(attestation)` | Reads a development server's simulated attestation, which never passes `verifyAttestation`. Its result says `mock: true`. |
| `ExpectedSigner(signer, pqPublicKey, chainId, vault, challenge)` | The verified enclave address and ML-DSA-65 key, the deployment, and the challenge that a request or connection sent. A response then verifies only with both its signatures. |
| `verifyResponse(expected, method, pathAndQuery, requestBody, status, signature, pqSignature, time, seq, echoedChallenge, body)` | Checks a response from the request as sent, the status, the five `X-Engine-*` header values (`null` when absent) and the body as received. It checks the ECDSA signature first, then the ML-DSA-65 signature. |
| `verifyResponseV2(expected, method, pathAndQuery, requestBody, status, signature, pqSignature, time, seq, echoedChallenge, epoch, turn, position, historySeq, prefix, body)` | Checks a version 2 answer, which a page asks for with `X-Engine-Version: 2`. It takes the same inputs as `verifyResponse` and the five header values that name the answer's history. It returns `history`, with `epoch`, `turn`, `position`, `seq` and `prefix`. It also returns `inner`, the hash that a fault proof takes beside the history. It rejects an answer without those headers. |
| `FrameVerifier.newV2(expected, pathAndQuery, heartbeatIntervalMs?)`, `.history`, `.inner` | A verifier for a stream opened with `version=2`, which takes only version 2 frames. `history` is what the last verified frame names, and `inner` is the hash that a fault proof takes beside it. |
| `FrameVerifier(expected, pathAndQuery, heartbeatIntervalMs?)`, `.verifyFrame(text, nowMs)`, `.confirmPoint(text, nowMs)`, `.check(nowMs)`, `.confirmed`, `.confirmedOffset`, `.unconfirmedFrom` | Checks each frame's text in the order received, at `nowMs` on the page's monotonic clock (`performance.now()`), and returns the message. It checks each frame's ECDSA signature, and at chain points the ML-DSA-65 signature, under the expected identity. `confirmed` is the last frame that a chain point covered, which a page may hold as final. The rules that reject a connection follow the table. |
| `wrapRequest(attestation, method, pathAndQuery, challenge, version, body)` | Wraps a request to the encryption key that a verified attestation identifies. The attestation is the result of `verifyAttestation` or `verifyMockAttestation`. `challenge` and `version` are the `X-Engine-Challenge` and `X-Engine-Version` values, or `undefined` for none. The page posts the result's `body` to its `path`, `/v1/wrapped`. The function rejects an attestation that identifies no encryption key, as one of a release from before the key does. |
| `unwrapAnswer(request, answer)` | Opens the answer to a wrapped request. The page then passes the result's `status`, `header(name)` and `body` to `verifyResponse`, against the request that it wrapped. |
| `wrapStream(attestation, op)`, `.message`, `.wrapNext(op)`, `.unwrapFrame(bytes)` | Wraps a signed stream connection's first quote request, which the page sends as the binary message `message`. `wrapNext` wraps each later request. `unwrapFrame` opens each binary message that the server sends afterwards, in order. The result is the text that `verifyFrame` or `confirmPoint` takes. |
| `wrapRequestForTests(…, seed)`, `wrapStreamForTests(attestation, op, seed)` | The same wraps with randomness from a 32-byte seed, for the known-answer vectors alone. Whoever knows the seed can read every wrap made with it, so they accept only a mock attestation, which only a development trading server serves. |
| `VerifiedAttestation.encryptionKey`, `.encryptionKeyId` | The attested encryption key in base64 and its id, or `undefined` for an attestation of a release from before the key. A page that wraps rejects such an attestation. |

`FrameVerifier` rejects the connection in these cases:

- at a failed chain point;
- when the oldest frame that no chain point has confirmed waits longer than the server's heartbeat
  interval plus 2 s;
- when 512 frames wait for a chain point.

When the page gives no heartbeat interval, `FrameVerifier` takes 5,000 ms. Call `check` on the
page's own timer as well. It detects a frame that has waited past the time limit. Once one frame
fails, every later frame fails too.

The server keeps trusted time, a time that it takes from signed Roughtime readings. It sends a bare
chain point when it loses trusted time, and before a message of 64 KiB or more. A page passes each
message whose top-level `type` property equals `point` to `confirmPoint`.

After a connection ends, the page resumes it after `confirmedOffset`, the newest log message that a
chain point confirmed. The page takes what the new connection sends in place of what it showed after
that message.

Each wrap that a page makes draws its randomness from the browser's `crypto.getRandomValues`.

A failed check throws its message as a string, which is the same message that the command-line tools
print.

The package holds these files:

- `engine_verify_bg.wasm`;
- its JavaScript module, `engine_verify.js`;
- the TypeScript types;
- `package.json`;
- `SHA256SUMS`.

The build uses a pinned Rust toolchain and wasm-bindgen, and it maps build paths to fixed names. A
commit therefore builds to the same bytes on any x86_64 Linux machine.

Each release publishes the package with its `SHA256SUMS` and the release's `release.toml`, as the
[image's release steps](../../image/README.md#release) describe. A web page should check the
`.wasm` file against the SHA-256 hash that it pins before using it.

## Layout

| Path | Contents |
| --- | --- |
| `src/lib.rs` | The exported functions and classes |
| `src/tests.rs` | The exports run natively against the attestation fixtures and the signed-answer vectors |
| `src/v2.rs`, `src/v2/tests.rs` | The version 2 exports, run natively against the version 2 vectors |
| `src/wrap.rs`, `src/wrap/tests.rs` | The wrapping exports, run natively against the wrap vectors |

## Testing

```shell
cargo test -p engine-verify-wasm
scripts/build-wasm-verifier.sh out/verifier
./scripts/dev-wasm-verifier.sh out/verifier
```

The first command runs the exports natively.

The second builds the package into `out/verifier`. It needs rustup with Rust 1.99.1 and its
`wasm32-unknown-unknown` target, and wasm-bindgen-cli 0.2.129. It fails if the module and its
JavaScript together exceed 1.5 MB gzipped.

The third runs the package under Node.js 18 or later against every attestation fixture and
signed-answer vector. It compares the package's verdicts with those of the `engine` command-line
tools. It also wraps and opens every wrap vector and compares the bytes with the vector's. The
check has passed when it prints `PASS: wasm and native verdicts match on <n> fixtures`.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).

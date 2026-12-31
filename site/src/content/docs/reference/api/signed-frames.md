---
title: Signed frames
description: How the enclave signs stream frames, chains them and confirms them with ML-DSA chain points, and how a client verifies a saved connection.
---

With `signed=1`, the server sends every stream message inside a frame that the enclave signs. A frame shows where a message came from and that it belongs to its place on its connection. The frames come from [the stream](/reference/api/stream/).

```json
{"v": 2, "n": 0, "time": 1792504804200, "msg": "<the message as a JSON string>", "sig": "0x…", "pq": "…"}
```

## Chaining

`n` counts the frames from 0, and `time` is the server's time in milliseconds. `msg` is the message as a JSON string. `sig` is the enclave's ECDSA signature over a keccak-256 digest. The digest covers the chain id, the vault, the connection's challenge, the opening request, the previous frame's digest, `n`, `time` and the hash of `msg`.

Each frame names the one before it, so a frame fits only in its own place on its own connection. A client closes the connection at the first frame that fails to verify.

## Chain points

Some frames also carry `pq`, the enclave's ML-DSA-65 signature over the text `engine.hybrid.v1` followed by the same digest. Each digest includes the one before it, so a frame with `pq` is a chain point. It confirms itself and the earlier frames on the connection.

The server places chain points as [the API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signed-frames) describes. See [signed frames](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signed-frames) for bare chain points and the messages that arrive outside a frame.

A client may show a frame once its ECDSA signature verifies, and holds it as confirmed once a chain point covers it. The client closes the connection when a `pq` does not verify or when an unconfirmed frame waits too long.

After a connection ends, the client resumes with `after` set to the newest offset that a chain point confirmed.

## Version 2 frames

With `version=2`, a frame has `v` set to 3 and carries a `head` with the signer epoch, the turn, the position and the log head's sequence number and prefix. It names the history that the frame comes from, as a version 2 answer does. See [signed answers, version 2](/reference/api/signed-answers-v2/).

## Verifying a saved connection

`engine verify-frames` checks a saved connection that holds one frame or bare point on each line, under the key from `--attestation` or `--pq-key`. `--arrivals <file>` supplies each line's arrival time in milliseconds, and `--answer-version 2` accepts version 2 frames.

For the exact digest, the chain point timing and the version 2 digest, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signed-frames).

---
title: The stream
description: How a client opens the WebSocket stream of the public log, resumes it by offset, and reads its messages and heartbeats.
---

`GET /v1/stream` opens a WebSocket that carries the public log. The server sends commands with their events, checkpoints and withdrawal authorisations in offset order. See [the stream](https://github.com/monkey-trading/engine/blob/main/docs/api.md#the-stream) for which messages arrive in a frame and which carry an offset. A connection can also carry signed frames, executable quotes, the operating status and the status notice.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/stream` | Opens the WebSocket stream. |

## Offsets and parameters

A log entry's place in the log is its offset, written `<seq>:<index>`. Each command has a sequence number, `seq`, and index 0 is the command itself.

| Parameter | Meaning |
| --- | --- |
| `from` | Starts at the first message of this sequence number. `from=0` is the whole log. |
| `after` | Resumes after this offset, the `offset` of the last message received. |
| `signed` | `1` sends each message in a signed frame, with heartbeats. It needs `challenge`. |
| `challenge` | 64 hexadecimal characters of fresh randomness, which every frame is signed under. |
| `status`, `notice`, `heads` | `1` also sends the operating status, the status notice or the log heads. Each needs `signed=1`. |
| `version` | `2` sends version 2 frames. It needs `signed=1`. |

Without `from` or `after`, the stream starts with the next message. A client resumes a dropped connection with `after`. A server that holds only the newest segments of the log rejects an earlier start with 400. The client then reads the earlier part from [the archive](/reference/api/attestation-and-archive/).

## Messages

Each message has a `type`, and log messages have an `offset`:

| `type` | Content |
| --- | --- |
| `command` | `seq`, `ts`, the `cmd`, its `events` and the enclave's `seal`. |
| `checkpoint` | A signed checkpoint with `seq`, the state `root` and the signature. |
| `withdrawal` | A signed withdrawal authorisation. |
| `pq`, `mac`, `signer` | ML-DSA-65 seals, journal MACs and signing keys, which a client copies as they arrive. |

## Heartbeats

With `signed=1`, the server sends a heartbeat frame when the connection opens and then regularly. The interval is the configuration's `api.heartbeat_interval`, which is 5 seconds by default. A heartbeat carries the last stored `head`, and a client treats the stream as stale when heartbeats stop for about two intervals.

The server can end a connection, and the client then resumes with `after`. A connection with `heads=1` can go quiet and stay open. See [the API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#the-stream) for the exact framing. The [signed frames](/reference/api/signed-frames/) page describes frame signatures, and [executable quotes](/reference/api/executable-quotes/) describes the quote subscription.

For the checkpoint fields, the log heads and the limits, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#the-stream).

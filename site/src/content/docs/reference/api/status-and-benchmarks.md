---
title: Status and benchmarks
description: The operating status, the operator's status notice, the benchmark interest rates and the financing rollover schedule.
---

The operating status is a summary of whether the server is running normally. These routes tell a client whether the trading server accepts orders, which notice the operator has set, and which interest rates and rollover time govern financing.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/status` | Returns whether the server accepts orders, and the holds, venue states and unpriced markets behind the answer. |
| GET | `/v1/notice` | Returns `{"notice": {"text": "…", "set_at_ms": 0}}`, or `{"notice": null}` when none is set. |
| GET | `/v1/benchmarks` | Returns the benchmark rates and the next financing rollover. |
| GET | `/v1/benchmarks/schedule` | Returns the rollover schedule for the operator's benchmark worker. |

## Operating status

`takes_orders` is false while an entry of `holds` stands. Each hold has a `cause` and `since_ms`.

| Cause | Meaning |
| --- | --- |
| `trusted_time` | The server has no recent signed time reading, or its clock has drifted from the latest reading. |
| `log_sync_held` | Writing a batch of commands to storage has taken too long. |
| `log_rollback` | A log head posted on chain is ahead of the server's own log, or differs from it. |
| `trace_horizon_stalled` | A catch-up reached the limit on one instruction's work. |

The answer also holds `trusted_time`, a `venues` list with a state for each venue and symbol, and `unpriced_markets`. A hold is separate from the checks that admission applies to a request. See docs/api.md: Operating status for when this answer is signed. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#operating-status) gives the details.

## Status notice

The notice is part of the state of the trading server, set and cleared by signed commands in the public log. Its text is 1 to 280 characters of plain text with no markup. After a rollback, the answer also holds `rollback`. It gives the checkpoint that the log was cut back to, the span rolled back and the resume time. After it appears or changes, a client compares its own record with the account endpoint. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#status-notice) describes the fields.

## Benchmark rates

`GET /v1/benchmarks` returns these fields.

| Field | Meaning |
| --- | --- |
| `next_rollover`, `rollover` | The time of the next daily financing charge, and its time zone, hour and minute. |
| `required` | The benchmarks that the listed markets use. |
| `history` | By benchmark and date, the rate applied, as an annual fraction such as `"0.04"`. |
| `undated` | By benchmark, the rate before its first dated rate, in basis points a year. |

`GET /v1/benchmarks/schedule` returns a `revision` number and the `rollover` time. With `?after=<revision>`, the server holds the request for up to 5 seconds until the revision changes. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#benchmark-rates) gives the details.

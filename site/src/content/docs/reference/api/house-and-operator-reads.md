---
title: The house and the operator
description: How a client reads the house's figures, the trading settings, dashboard series, and the operator and operator registry.
---

The house is the account that takes the other side of every trade. The operator runs the trading server within limits that the engine enforces. These routes are public reads.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/house` | Returns the house's cash, net asset value (NAV), exposure and client positions. |
| GET | `/v1/house/positions` | Returns one market's client positions by close-out distance and by profit. |
| GET | `/v1/house/state` | Returns the trading settings, pending notices and the latest checkpoint. |
| GET | `/v1/stats/series` | Returns the time series behind the dashboards. |
| GET | `/v1/operator` | Returns the operator key, elections and daily turns. |
| GET | `/v1/operators` | Returns the operator registry's candidates. |

## The house

`GET /v1/house` returns `cash`, `nav` and `gross_exposure`. It also returns `open_interest`, `open_positions` and `markets`, an array. The scan figures come from periodic scans of every account and are `null` until the first scan. `seq` and `snapshot_ms` date the scan.

`GET /v1/house/positions?market=<id>` requires `market`. It returns aggregates that name no account, in two groups. `closeout` groups positions by how far the market must move to close each account out. `profit` groups them by profit from entry.

## Trading settings

`GET /v1/house/state` returns `params`, the current trading settings, and `params_notice`, a pending change with its `effective_at`. It also returns `listing_notices` by market, `governance` while votes govern the settings, and the latest `checkpoint`.

## Series

`GET /v1/stats/series` returns one metric's buckets, oldest first. It takes `metric` and `resolution`, which are required, and `market`, `from_ms`, `to_ms` and `limit`. Some metrics need `market`. See [series](https://github.com/monkey-trading/engine/blob/main/docs/api.md#series). The resolution is `1m`, `1h` or `1d`.

The `metric` is one of `nav`, `cash`, `withdrawal_queue`, `total_staked`, `total_allocated`, `cumulative_distributed`, `long`, `short`, `volume`, `financing`, `monkey_per_loss` or `distributed_per_epoch`. The answer gives `entries` and `next`.

The server derives these figures from the log and rebuilds them at a start. Each answer states `begins_ms`, `begins_seq` and `from_genesis`, which says whether the data covers the whole log.

## The operator

`GET /v1/operator` returns `operator`, the key whose signed commands apply now, with `pq_key_id`, `pending_rotation`, `rotation_enabled`, `last_election`, the rotation sets, today's and tomorrow's turns, and the `enclave` address. The `turns` history takes `before` and `limit`.

`GET /v1/operators` lists the registry's approved candidates in registration order. Each gives `admin_key`, `enclave`, `self_bond`, `release`, `votes`, `eligible` and `role`. The route answers 404 on a server that reads no registry.

For scan timing, volume windows and the remaining fields, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#the-house-and-the-operator).

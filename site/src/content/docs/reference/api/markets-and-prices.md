---
title: Markets and prices
description: The markets endpoint with its specification, state and pricing fields, and the price history route with its parameters and paging.
---

A market is a tradable instrument with its own specification, trading hours and price. These routes return each market's specification and live state, and a market's price history.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/markets` | Returns an array with one object per market, except a binary option's strikes. No signature is needed. |
| GET | `/v1/markets/{id}/marks` | Returns one market's reference price history as open, high, low and close prices, oldest first. |

## The markets endpoint

Each object holds the market's specification and its live state. A basis point (bps) is one hundredth of one percent.

| Field | Meaning |
| --- | --- |
| `id`, `symbol`, `asset_class` | The market's number, its name such as `BTC-USD`, and its asset class. |
| `margin_tiers`, `spread_tiers` | The bands that set margin in bps, and spread in tenths of a basis point, by position value in US dollars. |
| `price_rules` | How many venues must quote, how recently, and how closely they must agree. |
| `max_slippage_bps` | The limit on how far a market order's price may be from its quoted price. See docs/api.md: Markets for how it applies. |
| `financing` | The benchmark rate that financing follows, and its markup. Financing is the daily charge for holding a position. |
| `house_cap_bps`, `house_cap_floor` | The cap on the house's net exposure. See docs/api.md: Markets for how markets that share an underlying count. The house is the account that takes the other side of every trade. |
| `min_level_distance_bps` | How far beyond the closing price a take profit or stop loss must lie. |
| `guaranteed_stop`, `knock_out`, `option` | Present for a market that offers guaranteed stops, is a knock-out market, or is an option series. |
| `open`, `reduce_only`, `pre_open` | Whether the market trades now, whether it accepts only trades that reduce a position, and its pre-open window if it is in one. |
| `mark`, `stress_level` | The last reference price, and the stress level that widens spreads in turbulent conditions. |
| `pricing` | Whether the market has a price now, and what each of its venues is doing. |

In a pre-open window, the market accepts orders, cancellations and level changes, but nothing executes until the reopening price. The launch settings set the window at 5 minutes before each opening of a session, and 30 minutes after a rollback.

## Pricing

`pricing` explains a market without a price. It holds `priced`, the counts `fresh_sources` and `min_sources`, `max_age_ms`, `max_divergence_bps` and a list of `sources`. When the market has no price, `unpriced` is `too_few_sources`, `diverging` or `out_of_range`. A closed market usually shows `too_few_sources`, so a client reads `open` first.

Each source has a `state`, such as `counts`, `diverging`, `stale`, `silent`, `delayed`, `down`, `off`, `not_expected` or `never_quoted`. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#markets) describes each state.

## Price history

| Parameter | Meaning |
| --- | --- |
| `resolution` | Required: `1s`, `1m`, `1h` or `1d`. |
| `from_ms`, `to_ms` | The window of bucket start times. |
| `limit` | Entries per page, from 1 to 2000, and 500 by default. |

The answer holds `market`, `resolution`, `entries`, `next` and `max_limit`. A longer window continues by passing `next` as `from_ms`. Each entry has a `provenance`. The value `log_derived` marks a bucket computed from the public log. The value `seeded_from_provider` marks a bucket from a market-data provider, which the public log does not prove. [The reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#price-history) gives the details.

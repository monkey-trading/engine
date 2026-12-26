<!-- prose-check -->
# Volatility source: the public BTC and ETH options data

The options calibration study, which [its README](../README.md) describes, sizes BTC and ETH options
and binary bets from public options data. This page reports what each venue served, as read on 1
December 2026.

## Deribit

Deribit lists BTC and ETH options with weekly, monthly and daily expiries. It is the venue whose
volatility index (DVOL) the market quotes. Every endpoint below is a plain GET, with no key and no
login.

The page uses these terms:

- **Implied volatility (IV)** is the volatility at which an option's price fits the Black-Scholes
  model.
- **An option's Greeks** are its sensitivities to its inputs.
- **An option's mark** is the venue's fair price for it.
- **A volatility surface** is IV across strikes and expiries, and **a smile** is one expiry's slice
  of it.
- **An option's forward** is the price agreed now for delivery of the underlying at its expiry.

Deribit serves these, and needs no key for any of them:

- **The live chain.** `public/get_book_summary_by_currency?currency=BTC&kind=option` returns every
  listed option with its bid, ask, mark and `mark_iv`. On 1 December 2026, the venue listed 914 BTC
  and 722 ETH instruments. Of the ETH instruments, 486 were monthly, 114 weekly and 122 daily.
- **A quote for one instrument.** `public/ticker` gives its IV, Greeks, and bid and ask IV. The
  venue also serves `public/get_order_book`, and the public WebSocket channels
  `ticker.<instrument>` and `book.<instrument>`.
- **The volatility index.** `public/get_volatility_index_data` serves DVOL, the 30-day index. It is
  hourly from 10 April 2021, per minute for about six months (from 21 May 2026), and per second for
  the most recent hours. A call returns at most the 1,000 most recent values within the time range
  that it requests.
- **A history of IVs.** The venue stores no surface, so a surface is rebuilt from the trades.
  `history.deribit.com/api/v2/public/get_last_trades_by_currency_and_time` returns every option
  trade from 2017, for expired instruments too, with its `iv` and its `index_price`. `index_price`
  is the venue's index price of the underlying at the time of the trade.

The documentation's Rate Limits article says that "Public, non-authorized API requests are
rate-limited on a per-IP basis". A request that does not reach the matching engine costs 500
credits. The credits come from a pool of 50,000, which refills by 10,000 a second. The refill
therefore allows 20 requests a second.

Past that rate, a request is "temporarily rejected or the connection disconnected". This study paced
itself at about three requests a second, and met no rejection across several thousand calls.

## Alternatives with the same facts

OKX, Bybit, Binance, Aevo and Thalex serve their option chains with no key. Derive serves its app's
public endpoints, but the host that its documentation names was unreachable on 1 December.

| Venue | Public data, no key | History |
|---|---|---|
| Derive (`api.derive.xyz`, formerly Lyra) | the app's public endpoints; the host that its documentation names was unreachable on 1 December | none public |
| OKX (`/api/v5/public/opt-summary`) | IV, Greeks and forward for every option | none public |
| Bybit (`/v5/market/tickers?category=option`) | bid and ask IV, mark and Greeks | none public |
| Binance (`eapi.binance.com/eapi/v1/mark`) | mark IV, bid and ask IV, Greeks | none public |
| Aevo (`api.aevo.xyz/markets`), Thalex (`thalex.com/api/v2/public/instruments`) | instruments, marks | none public |

None of the alternatives keeps a history of IVs. A calibration to an alternative venue would
therefore need that venue's IVs recorded from the day that recording began. Of the venues, Deribit alone serves enough history to
rebuild five years of expiry-level smiles, and the study uses it.

## What this study did with the data

The study pulled the data by hand, at a slow pace, for research only. It wrote the data to
`data/raw/`, which git ignores. Nothing that the venue served is committed: not the trades, not the
volatility index, and not the daily fits derived from them.

`results/` carries the study's own summary figures and its proposals, `results/proposal.toml` for
the options and `results/binary_proposal.toml` for the binary bets. The figures include quantiles,
the proposed limits, and how often history broke each limit. To run the stages again, first pull the
data with `fetch.py`, following the commands in
[the README's re-running section](../README.md#re-running).

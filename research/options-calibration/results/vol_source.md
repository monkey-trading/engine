# Volatility source: the public BTC and ETH options data and its published terms

Read on 1 December 2026. This page reports what each venue serves and what its published terms say about
using public market data. It makes no judgement on whether any use is allowed; that is for the owner.
Quotes are the venues' own words, copied from the pages named.

## Deribit

Deribit lists BTC and ETH options with weekly, monthly and daily expiries, and is the venue whose
volatility index (DVOL) the market quotes. Every endpoint below is a plain GET with no key and no login.

| Fact | Deribit |
|---|---|
| Live chain | `public/get_book_summary_by_currency?currency=BTC&kind=option` returns every listed option with bid, ask, mark and `mark_iv`; 914 BTC and 722 ETH instruments on 1 December 2026 (ETH: 486 monthly, 114 weekly, 122 daily) |
| Per-instrument quote | `public/ticker` (IV, Greeks, bid and ask IV), `public/get_order_book`, and the public WebSocket channels `ticker.<instrument>` and `book.<instrument>` |
| Volatility index | `public/get_volatility_index_data` (DVOL, 30-day): hourly from 10 April 2021, per minute for about six months (from 21 May 2026), per second for the most recent hours; a call returns the newest 1,000 buckets of its range |
| History of IVs | no stored surface. `history.deribit.com/api/v2/public/get_last_trades_by_currency_and_time` returns every option trade with its `iv` and the `index_price`, for expired instruments too, from 2017; a surface is rebuilt from the trades |
| Key | none for any call above |
| Rate limit | the docs (Rate Limits article): "Public, non-authorized API requests are rate-limited on a per-IP basis", with non-matching-engine requests at 500 credits, a pool of 50,000 and a refill of 10,000 a second, which is 20 requests a second; "temporarily rejected or the connection disconnected" past it. This study paced itself at about three requests a second and met no refusal across several thousand calls |

### Published terms on market data

The terms are Deribit FZE's Exchange Membership Terms, version 13 August 2026
(`support.deribit.com/hc/en-us/articles/25944532191645`). The same wording is in Deribit's January 2021
terms update (`insights.deribit.com/exchange-updates/deribit-updates-terms-of-service-as-of-29-january-2021/`,
article 4.6).

> 2.10 The use of market data and/or derived data is for personal use only. You are not allowed to
> aggregate, resell, publish, forward or in any other way process market data and/or derived data (except
> for personal use) without prior written approval from us. Our contact details are set out at clause 38
> (Communications and Notices)

> 27.1 (i) you will not perform any (distributed) denial of service or other malicious attacks, or conduct
> any systematic or automated data collection activities (including without limitation scraping, data
> mining, data extraction and data harvesting) on our systems;

> 37.3 You must not modify, copy, display, distribute or commercially exploit any of our Intellectual
> Property Rights or materials [...]

> 37.1 All Intellectual Property rights in the Exchange or Brokerage Services, and all content included in
> or made available as part of our services or the Website, is our property or the property of Deribit, its
> Related Parties or its licensors [...]

> 15.5 We may charge you a fee for accessing Deribit via an API which is supported by us.

The terms are written for members of the exchange. The study found no separate market-data licence, API
licence or data page on `docs.deribit.com` or `deribit.com`, and no published commercial data agreement. 2.10
names a route: prior written approval from Deribit.

## Alternatives with the same facts

All five serve their option chains with no key. Their terms differ. The first two were read in full; the
others could not be retrieved by this study and are listed so the owner can read them.

| Venue | Public data, no key | History | Terms on market data |
|---|---|---|---|
| Derive (`api.derive.xyz`, formerly Lyra) | the app's public endpoints; the host named in its docs was unreachable on 1 December | none public | Data Usage Policy, updated 30 June 2026: "3.1 [...] you may access and use Derive Data solely for your own personal or internal trading, risk management, account monitoring, research and operational use"; "4.1 [...] you must not: (a) redistribute, resell, sublicense, publish, broadcast, syndicate, transmit, or otherwise make Derive Data available to any third party; (b) use Derive Data for any commercial purpose, including in connection with any trading service, brokerage, exchange, venue, data product, index, benchmark [...]"; "(e) scrape, harvest, cache, store, systematically extract, bulk download, or collect Derive Data by automated means"; "5.1 Access to public or semi-public APIs, WebSocket streams, feeds, files, dashboards, pages, or endpoints does not make Derive Data free for unrestricted commercial use." |
| OKX (`/api/v5/public/opt-summary`) | IV, Greeks and forward for every option | none public | API Agreement, last updated 28 July 2026: "9.4 [...] You may access and use Market Data solely for your own personal, non-commercial trading and account management purposes. You may not: (a) resell, redistribute, publish, display, or otherwise make Market Data available to any third party [...]"; "The fact that Market Data is publicly accessible does not grant any right to redistribute, resell, or commercially exploit that data."; "Users who require high-frequency or large-scale access to Market Data for commercial or institutional purposes must obtain a separate data licensing agreement with OKX." |
| Bybit (`/v5/market/tickers?category=option`) | bid and ask IV, mark and Greeks | none public | not retrieved: the pages the study found were scripts the fetch could not read |
| Binance (`eapi.binance.com/eapi/v1/mark`) | mark IV, bid and ask IV, Greeks | none public | not retrieved: the terms page the study fetched carried no clause on market data and linked a separate terms page it could not read |
| Aevo (`api.aevo.xyz/markets`), Thalex (`thalex.com/api/v2/public/instruments`) | instruments, marks | none public | not retrieved: the terms URLs the study tried returned 404 |

None of the alternatives keeps a history of IVs, so a calibration to them would start from the day it
began recording. Of the venues, Deribit alone serves enough history to rebuild five years of expiry-level
smiles, and the study uses it.

## What this study did with the data

The pulls are by hand, paced, for research, and written to `data/raw/`, which git ignores. Nothing the venue
served is committed: not the trades, not the volatility index, and not the daily fits derived from them.
`results/` carries the study's own summary figures (quantiles, bounds and hit counts) and the proposal.
Re-running the stages needs `fetch.py` against the venue again.

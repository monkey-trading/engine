<!-- prose-check -->
# Source audit

A market's close-spread ceiling caps the total spread that a trader pays to close a position. This
audit separates access to a data source from evidence that is good enough to choose a ceiling for
production. The study has changed no raw observation, and redistributes none.

## Bounded acquisition results

The crypto and FX probe batch that the study kept made 18 requests, and received 12,647 bytes of
response bodies. Nine payloads decoded:

- four five-second samples from Binance, each of five one-second bars;
- three trade snapshots from Coinbase;
- two order books from Kraken, each one price level deep.

Seven requests to Dukascopy failed while setting up TLS, and TrueFX returned only whitespace. FRED
returned the start of a CSV file with no date limit, and the file exceeded its size cap. These are
incomplete inputs, and they do not show zero volatility or closed sessions. The crypto observations
are not quotes taken at the same time that can be compared. A provider's timestamps are not the
times at which the client received the data.

[The access manifest](results/source_access_crypto_fx.json) records each request's retrieval time
in UTC, the hash of its original body and its explicit outcome. The original response bodies stay
in the study's audit area, which the repository does not track.

A separate acquisition for equities and futures made 48 requests. It kept 460,301 bytes of response
bodies and 35,164 bytes of headers, below its budget of 1 MB. It obtained three days of hourly
samples from the provider for all 20 shares, and for ten index and commodity proxies that are
explicitly marked as unqualified.

A CSV range from JPX held 19 dated settlement records for large Nikkei futures. The range was the
start of a larger file, and the study established neither a checksum of the whole file nor the
times of executions. The acquisition also captured a limited set of split, dividend and earnings
records, which do not make a complete history of events. The original responses, including the
failures and the partial files, stay private and unchanged.

[The coverage file](results/source_coverage_equities_futures.csv) and
[the request metadata](results/source_requests_equities_futures.csv) keep each instrument's aliases,
the sample dates, the time zones, the byte counts and the checksums of the kept bodies. They publish
no quotes.

The new equity samples include current quote records with zero volume, appended to the historical
bars. One request for historical earnings also returned a current quote from outside its window.
Those records stay flagged, and must not enter historical returns. The study cleaned no gaps and
applied no assumed split adjustment. The provider's own basis for adjusting prices is unverified.

Yahoo's metadata gives the exchange's current offset from UTC, which does not settle daylight saving
time in the past. Each observation therefore needs the IANA time zone rules for its date. None of
these small samples shows how far the reference price diverged over the execution horizon in the
past. None shows the genuine gaps at which dated contracts reopened.

The standalone auditor, `observations.py`, validates the kept manifests and the formats that it
names explicitly. These include the change in the unit of Binance's archive timestamps. Decoding
Dukascopy data needs a scale verified for each currency pair. It also needs an anchor, which is the
UTC start of the hour that a legacy tick file covers.

The study does not make up the tick data that is missing. A payload counts as decoded when it passes
the format checks, which does not mean that its history is fit for calibration.

| Input | Available | Appropriate use | Missing evidence |
|---|---|---|---|
| The pinned production genesis | Committed. The study checks the digest of the parameters and market fields that it reads. | Instrument IDs, parameters, margins, calendars, and the limits on the reference price's age and divergence | The actual production reference providers and contracts for each market |
| The [exposure-cap study](../cap-calibration/README.md)'s catalogue and transformation code | Committed, with the full SHA-256 checked | Tracing the source tickers, and explaining changes | An independent audit of the contract-roll gaps that the grid presumes and leaves out |
| The exposure-cap study's hourly NPZ grid | Committed, with the full SHA-256 checked | Coarse historical stress context, in time order | Unmodified gaps, quotes and source ages, and independent observations taken at the same time |
| The exposure-cap study's raw pulls | Not committed | Fetching them again, subject to access and terms, and keeping each response | The original response hashes, the retrieval metadata and the contract identifiers |
| Binance's spot kline REST API | A minimal historical BTC request succeeded with HTTP 200. | Spot bar observations, and possibly validation at the minute scale alongside other sources | The USD/USDT basis, other venues, observations below a minute, and clearance to redistribute |
| Yahoo's chart REST API | A minimal historical AAPL request succeeded with HTTP 200. | Exploratory cross-checks against proxies | Documented service guarantees, data licensing, contract rolls and corporate actions |

The minimal access probes on 23 October 2026 requested three one-minute BTCUSDT rows from
`2024-10-27T00:00:00Z`, and AAPL's daily observations from `2024-10-27` to `2024-10-29`. They
downloaded 506 and 1,304 bytes. The study read their bodies only to establish access. It did not
keep them as calibration data or use them in results. An access probe does not approve the data's
quality or licensing. The Yahoo terms page could not be retrieved, and returned HTTP 999.

This study inherits its fetch code from the exposure-cap study. That code describes raw source
windows from 28 October 2024 to 17 October 2026 for hourly bars, and from 2016 for daily bars. This
pipeline uses only the committed grid of 102 weeks, which ends on 12 October 2026.

The pipeline calibrates on the first 78 weeks and validates on the last 24. It does not shuffle at
random, fill forward or extrapolate into closed hours. Every output marks the hourly tails as
statistics of a transformed proxy.

## Provider documentation

- [Binance's market-data endpoint documentation](https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/rest-api/market)
  documents `/api/v3/klines`. The inherited endpoint is
  `https://data-api.binance.vision/api/v3/klines`.
- The inherited Yahoo endpoint is `https://query1.finance.yahoo.com/v8/finance/chart/<ticker>`. A
  public endpoint that works does not establish a licensed service for historical data.
- [Yahoo's terms](https://legal.yahoo.com/us/en/yahoo/terms/otos/index.html) could not be retrieved
  at the time of the audit. Do not describe the rights to redistribute as verified.
- [Coinbase's market-data terms](https://www.coinbase.com/legal/market_data), checked on
  23 October 2026, restrict external distribution of data and derived research, and certain
  benchmark uses, without written consent. No such permission is established here.
- [TrueFX's terms](https://www.truefx.com/truefx-terms-and-conditions/) describe internal analysis,
  and prohibit redistribution of price content. The empty access probe supplies no observations.
- [Binance's archive documentation](https://raw.githubusercontent.com/binance/binance-public-data/master/README.md)
  says that the spot archive's timestamps are in microseconds from 2025 onward. The REST and archive
  formats must each be chosen explicitly. The study never guesses a timestamp's unit from its size.

## Data needed before numerical adoption

Before the study's figures can be adopted, each asset class needs more data:

- Crypto needs independent observations from venues, source timestamps, and the conversion to USD
  with its basis.
- FX needs independent spot references taken at the same time, including the reopenings after
  weekends and holidays.
- Indices and commodities need named futures contracts, dated roll rules and the history of each
  contract. A cash index cannot silently replace a futures contract that trades for longer hours.
- Shares need records of splits, dividends and other corporate actions, observations at the open of
  the regular session, and stress around earnings and other events.

Every class needs enough observations over the execution horizon to measure the reference price's
age and divergence. No convenient multiple of volatility supplies these missing observations.

Without that evidence, the study keeps the genesis limits on the reference price's age and
divergence as the bound on its error. Those limits are `max_age_ms` and `max_divergence_bps`. The
study labels every proposed ceiling as of moderate or low confidence.

A market whose statistics are missing or too thin is blocked, and takes no value from another
market. Adopting the ceilings in production needs the owner's objective and values, once the
results have been reviewed.

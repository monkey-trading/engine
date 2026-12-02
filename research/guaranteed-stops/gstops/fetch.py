"""Pulls the two public sources this study adds to the cap study's.

- Yahoo Finance daily bars (open, high, low, close, with dividend and split events) for the 20 US
  shares from 2016, by the cap study's own `fetch.markets.yahoo`: the overnight gap is a day's
  open against the day before's close, which the portfolio-margin study's closes alone cannot give.
- SEC EDGAR's submissions for each share's issuer: its Form 8-K filings that carry Item 2.02
  (Results of Operations and Financial Condition), whose acceptance times date each earnings
  release. EDGAR's data are public; the SEC asks automated clients to stay under 10 requests a
  second, which `PAUSE` keeps to a fifth of.

Raw responses are stored as fetched, gzipped, under the gitignored `data/raw/`.
"""

import gzip
import json
import time

from gstops.common import RAW, SHARES

SEC_TICKERS = "https://www.sec.gov/files/company_tickers.json"
SEC_SUBMISSIONS = "https://data.sec.gov/submissions/"
PAUSE = 0.5
YAHOO_TICKER = {"BRK.B": "BRK-B"}


def get(url: str, attempts: int = 5) -> bytes:
    import urllib.request

    for attempt in range(attempts):
        try:
            req = urllib.request.Request(url, headers={"user-agent": "research-fetch/1.0"})
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.read()
        except Exception:
            if attempt == attempts - 1:
                raise
            time.sleep(2 * (attempt + 1))
    raise AssertionError("unreachable")


def save(path, body: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(gzip.compress(body))


def shares_daily() -> None:
    from fetch import markets as f

    for symbol in SHARES:
        f.yahoo(RAW, YAHOO_TICKER.get(symbol, symbol), "1d", f.DAILY_START)
        print(f"yahoo {symbol}", flush=True)


def earnings_filings() -> None:
    tickers = RAW / "sec" / "company_tickers.json.gz"
    if not tickers.exists():
        save(tickers, get(SEC_TICKERS))
    listing = json.loads(gzip.decompress(tickers.read_bytes()))
    cik = {row["ticker"]: row["cik_str"] for row in listing.values()}
    for symbol in SHARES:
        c = f"{cik[YAHOO_TICKER.get(symbol, symbol)]:010d}"
        main = RAW / "sec" / f"CIK{c}.json.gz"
        if not main.exists():
            save(main, get(f"{SEC_SUBMISSIONS}CIK{c}.json"))
            time.sleep(PAUSE)
        for extra in json.loads(gzip.decompress(main.read_bytes()))["filings"]["files"]:
            path = RAW / "sec" / extra["name"].replace(".json", ".json.gz")
            if not path.exists():
                save(path, get(SEC_SUBMISSIONS + extra["name"]))
                time.sleep(PAUSE)
        print(f"sec {symbol} CIK{c}", flush=True)


def fetch_all() -> None:
    shares_daily()
    earnings_filings()

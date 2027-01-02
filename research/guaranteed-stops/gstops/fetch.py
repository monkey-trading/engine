"""Downloads the two public sources that this study adds to the cap study's data.

The first source is Yahoo Finance's daily bars for the 20 US shares, from 2016. The bars hold the open, high, low
and close, with dividend and split events. The download uses the cap study's own `fetch.markets.yahoo`. The
overnight gap is a day's open against the previous day's close. The portfolio-margin study's closes alone cannot
give it.

The second source is the SEC EDGAR submissions of each share's issuer. The study dates each earnings release by
the acceptance time of an issuer's Form 8-K filing that carries Item 2.02, which is Results of Operations and
Financial Condition. `shares.filings` selects those filings. This module stores every submissions file without
selecting. EDGAR's data are public. The SEC asks automated clients to make fewer than 10 requests a second, and
`PAUSE` keeps the requests to a fifth of that rate.

The module stores each raw response as it was fetched, gzipped, under the directory `data/raw/`, which git
ignores. A file that already exists is not fetched again.

The module does not derive anything from the responses. `shares.derive` does.
"""

import gzip
import json
import time

from gstops.common import RAW, SHARES

SEC_TICKERS = "https://www.sec.gov/files/company_tickers.json"
SEC_SUBMISSIONS = "https://data.sec.gov/submissions/"
PAUSE = 0.5  # Seconds to wait after each request to the SEC, which is 2 requests a second.
# The ticker on Yahoo Finance and in the SEC's ticker list, for a share whose symbol here differs.
YAHOO_TICKER = {"BRK.B": "BRK-B"}


def get(url: str, attempts: int = 5) -> bytes:
    """Returns the body of `url`, after up to `attempts` tries that wait 2 s, 4 s and so on between them.

    The function raises the last error when every try fails.
    """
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
    """Writes `body` gzipped to `path`, and creates the directories above it."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(gzip.compress(body))


def shares_daily() -> None:
    """Fetches the daily bars of every share in `SHARES`."""
    from fetch import markets as f

    for symbol in SHARES:
        f.yahoo(RAW, YAHOO_TICKER.get(symbol, symbol), "1d", f.DAILY_START)
        print(f"yahoo {symbol}", flush=True)


def earnings_filings() -> None:
    """Fetches the SEC's ticker list, and each share's submissions file and the older files that it lists."""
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
    """Fetches the daily bars, then the filings."""
    shares_daily()
    earnings_filings()

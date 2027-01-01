"""This module fetches and derives the daily price history from 2016 for every launch market.

Fetching uses the cap study's pulls (`fetch.markets`) for Binance and Yahoo Finance. It uses its own `fred`
function for FRED. The module pulls the daily series only. The raw responses are stored in the gitignored
`data/raw/`.

Deriving uses the cap study's `derive.markets.daily_closes`. That function reads FRED's official series where
the cap study lists one, and otherwise the public series. The public series is the adjusted close where the
source gives one, which is dividend-adjusted for shares. The module writes `data/derived/daily_logclose.csv`,
with one row for each date and one column for each market. Each cell is the natural log of the close, or blank
where the market has no close on that date. It also writes `data/derived/daily_sources.csv`. That file has each
market's source, first and last date, and number of days.

A market's daily return is the difference between its log closes on consecutive dates that it has. A pair's
return is the difference over the dates that both markets have.

This module does not read the hourly bars, which `hourly` does.
"""

import csv
from datetime import UTC, datetime

import numpy as np

from pm.common import DERIVED, RAW, launch_symbols


def fred(series_id: str) -> None:
    """Downloads one FRED series from 2016-01-01 with curl. If its file exists, the function does nothing.

    The file is stored gzip-compressed in `data/raw/fred/`, the place where the cap study stores FRED series. The
    cap study's urllib call times out on the full-history endpoint of FRED, and the `cosd` parameter shortens
    the answer. The function tries six times and waits longer after each failure.

    Error cases:
    - six attempts in a row give no CSV, and the function raises `RuntimeError`
    """
    import gzip
    import subprocess
    import time

    path = RAW / "fred" / f"{series_id}.csv.gz"
    if path.exists():
        return
    url = f"https://fred.stlouisfed.org/graph/fredgraph.csv?id={series_id}&cosd=2016-01-01"
    for attempt in range(6):
        out = subprocess.run(["curl", "-s", "-m", "60", "--fail", url], capture_output=True)
        if out.returncode == 0 and out.stdout.startswith((b"observation_date,", b"DATE,")):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(gzip.compress(out.stdout))
            return
        time.sleep(3 * (attempt + 1))
    raise RuntimeError(f"FRED {series_id}: no answer")


# FRED's S&P 500 series holds one year of closes. The same cash close comes from the public chart series.
SUBSTITUTE = {"US500": "^GSPC"}


def fetch() -> None:
    """Downloads the daily series of every launch market into `data/raw/`.

    A market whose cap-study source is Binance comes from Binance, and the others from Yahoo Finance. A market
    with a FRED series also gets that series. US500 also gets its substitute series.
    """
    from catalogue import FRED_BENCHMARKS, FRED_CHECKS, SERIES  # noqa: F401
    from fetch import markets as f

    symbols = launch_symbols()
    for symbol in symbols:
        source, ticker, _ = SERIES[symbol]
        if source == "binance":
            f.binance(RAW, ticker, "1d", f.DAILY_START)
        else:
            f.yahoo(RAW, ticker, "1d", f.DAILY_START)
        if symbol in FRED_CHECKS:
            fred(FRED_CHECKS[symbol])
        if symbol in SUBSTITUTE:
            f.yahoo(RAW, SUBSTITUTE[symbol], "1d", f.DAILY_START)
        print(f"fetched {symbol}", flush=True)


def derive() -> None:
    """Writes `daily_logclose.csv` and `daily_sources.csv` in `data/derived/` from the raw pulls."""
    from catalogue import SERIES
    from derive.markets import daily_closes

    symbols = launch_symbols()
    series, sources = {}, {}
    for symbol in symbols:
        source, ticker, _ = SERIES[symbol]
        if symbol in SUBSTITUTE:
            name, ts, close = daily_closes(RAW, "-", "yahoo", SUBSTITUTE[symbol])
        else:
            name, ts, close = daily_closes(RAW, symbol, source, ticker)
        days = [datetime.fromtimestamp(t, UTC).date().isoformat() for t in ts]
        series[symbol] = dict(zip(days, np.log(close)))  # If a date repeats, its last row wins.
        sources[symbol] = name
    dates = sorted({d for s in series.values() for d in s})
    DERIVED.mkdir(parents=True, exist_ok=True)
    with (DERIVED / "daily_logclose.csv").open("w", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["date", *symbols])
        for d in dates:
            w.writerow([d, *[f"{series[s][d]:.6f}" if d in series[s] else "" for s in symbols]])
    with (DERIVED / "daily_sources.csv").open("w", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["symbol", "source", "first", "last", "days"])
        for s in symbols:
            ds = sorted(series[s])
            w.writerow([s, sources[s], ds[0], ds[-1], len(ds)])


def load() -> tuple[list[str], list[str], np.ndarray]:
    """Returns the dates, the symbols and the log closes, with NaN where a market has no close."""
    with (DERIVED / "daily_logclose.csv").open() as fh:
        rows = list(csv.reader(fh))
    symbols, body = rows[0][1:], rows[1:]
    x = np.array([[float(v) if v else np.nan for v in r[1:]] for r in body])
    return [r[0] for r in body], symbols, x


def returns(x: np.ndarray, cols: list[int]) -> np.ndarray:
    """Returns the differences of the log closes in `cols` between consecutive dates on which all of them have a close.

    The result has one row for each such date after the first and one column for each entry of `cols`. A
    difference can span several calendar days.
    """
    sub = x[:, cols]
    sub = sub[np.isfinite(sub).all(axis=1)]
    return np.diff(sub, axis=0)


def returns_dated(dates: list[str], x: np.ndarray, cols: list[int]) -> tuple[list[str], np.ndarray]:
    """Returns the later date of each row and the differences that `returns` gives."""
    ok = np.isfinite(x[:, cols]).all(axis=1)
    idx = np.flatnonzero(ok)
    return [dates[i] for i in idx[1:]], np.diff(x[idx][:, cols], axis=0)

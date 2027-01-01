"""This module reads the raw pulls of `opts.fetch` from `data/raw/` into arrays. It also reads the cap study's hourly
bars.

This module does not fetch or write anything.
"""

import csv
import gzip
from datetime import datetime, timedelta, timezone

import numpy as np

from opts.common import RAW


def read_rows(path):
    """Returns the rows of a gzip-compressed CSV file as lists of strings, without the header."""
    with gzip.open(path, "rt", newline="") as fh:
        r = csv.reader(fh)
        next(r)
        return list(r)


def dvol(cur: str, resolution: int):
    """Returns `(ts_ms, open, close)` of the volatility index at a resolution of 3600 or 60 seconds."""
    rows = read_rows(RAW / "dvol" / f"{cur}_{resolution}.csv.gz")
    a = np.array([[float(r[0]), float(r[1]), float(r[4])] for r in rows])
    return a[:, 0].astype(np.int64), a[:, 1], a[:, 2]


def trades_days(cur: str):
    """Returns `(date, path)` for every day with a file of trades of the currency `cur`, in date order."""
    out = []
    for p in sorted((RAW / "trades" / cur).glob("*.csv.gz")):
        out.append((datetime.strptime(p.name[:10], "%Y-%m-%d").replace(tzinfo=timezone.utc), p))
    return out


def trades(path):
    """Returns the columns `(ts_ms, instrument, iv, index, amount)` of a day's file, without the trades that have no
    IV."""
    rows = [r for r in read_rows(path) if r[2] not in ("", "None")]
    if not rows:
        return np.zeros(0, np.int64), [], np.zeros(0), np.zeros(0), np.zeros(0)
    return (np.array([int(r[0]) for r in rows], np.int64), [r[1] for r in rows],
            np.array([float(r[2]) for r in rows]), np.array([float(r[3]) for r in rows]),
            np.array([float(r[4]) for r in rows]))


def index_minutes(symbol: str):
    """Returns `(ts_s, high, low, close)` of Coinbase's one-minute candles of `symbol`, in time order, with one row
    for each time."""
    rows = []
    for p in sorted((RAW / "index" / symbol).glob("*.csv.gz")):
        rows += read_rows(p)
    a = np.array([[float(x) for x in r[:5]] for r in rows])
    a = a[np.argsort(a[:, 0])]
    a = a[np.concatenate([[True], np.diff(a[:, 0]) > 0])]
    return a[:, 0].astype(np.int64), a[:, 2], a[:, 1], a[:, 4]


def hour_series(cur: str, only_cap_hours: bool = False):
    """Returns the hourly log returns and the volatility index at each hour's start, on one grid.

    The cap study's bars, read in place, cover 102 weeks. Unless `only_cap_hours` is set, Coinbase's hourly candles
    extend the grid back to the first hour of the volatility index. The function returns `(hours, returns, dvol)`. The
    hours are in milliseconds. A return is the change of the log price from the previous hour's close to the hour's
    close. For the cap study's hours, it is the bar's gap plus the bar's close against its own open. A missing return
    or index value is NaN. The array `dvol` has one more entry than the hours. The last entry is the index at the end
    of the last hour.
    """
    from opts.common import CAP_BARS, HISTORY_START, HOUR_MS, ms

    z = np.load(CAP_BARS, allow_pickle=False)
    syms = [str(s) for s in z["symbols"]]
    bars = z["bars"][:, syms.index(f"{cur}-USD")].astype(float) / float(z["unit"])
    cap0 = ms(datetime.fromisoformat(str(z["week0"])))
    cap_ret = bars[:, 3] + bars[:, 0]
    start = cap0 if only_cap_hours else ms(HISTORY_START)
    n_cap = len(cap_ret)
    n_pre = (cap0 - start) // HOUR_MS
    ret = np.full(n_pre + n_cap, np.nan)
    ret[n_pre:] = cap_ret
    if n_pre:
        rows = read_rows(RAW / "hours" / f"{cur}-USD.csv.gz")
        close = {int(float(r[0])) * 1000: float(r[4]) for r in rows}
        for i in range(n_pre):
            t = start + i * HOUR_MS
            if t in close and t - HOUR_MS in close:
                ret[i] = np.log(close[t] / close[t - HOUR_MS])
    hours = start + HOUR_MS * np.arange(n_pre + n_cap, dtype=np.int64)
    ts, op, _ = dvol(cur, 3600)
    look = dict(zip(ts.tolist(), op.tolist()))
    d = np.array([look.get(int(h), np.nan) for h in hours] + [look.get(int(hours[-1]) + HOUR_MS, np.nan)])
    return hours, ret, d


def short_days(cur: str):
    """Returns `(date, path)` for every day of the pull of the six hours before expiry, in date order."""
    return [(datetime.strptime(p.name[:10], "%Y-%m-%d").replace(tzinfo=timezone.utc), p)
            for p in sorted((RAW / "short" / cur).glob("*.csv.gz"))]

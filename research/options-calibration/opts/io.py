"""Readers of the raw pulls."""

import csv
import gzip
from datetime import datetime, timedelta, timezone

import numpy as np

from opts.common import RAW


def read_rows(path):
    with gzip.open(path, "rt", newline="") as fh:
        r = csv.reader(fh)
        next(r)
        return list(r)


def dvol(cur: str, resolution: int):
    """(ts_ms, open, close) of the volatility index at a resolution in seconds (3600 or 60)."""
    rows = read_rows(RAW / "dvol" / f"{cur}_{resolution}.csv.gz")
    a = np.array([[float(r[0]), float(r[1]), float(r[4])] for r in rows])
    return a[:, 0].astype(np.int64), a[:, 1], a[:, 2]


def trades_days(cur: str):
    """Every day with trades: (date, path), in order."""
    out = []
    for p in sorted((RAW / "trades" / cur).glob("*.csv.gz")):
        out.append((datetime.strptime(p.name[:10], "%Y-%m-%d").replace(tzinfo=timezone.utc), p))
    return out


def trades(path):
    """(ts_ms, instrument, iv, index, amount) columns of a day's file; trades with no IV are dropped."""
    rows = [r for r in read_rows(path) if r[2] not in ("", "None")]
    if not rows:
        return np.zeros(0, np.int64), [], np.zeros(0), np.zeros(0), np.zeros(0)
    return (np.array([int(r[0]) for r in rows], np.int64), [r[1] for r in rows],
            np.array([float(r[2]) for r in rows]), np.array([float(r[3]) for r in rows]),
            np.array([float(r[4]) for r in rows]))


def index_minutes(symbol: str):
    """(ts_s, high, low, close) of Coinbase one-minute candles, in order, de-duplicated."""
    rows = []
    for p in sorted((RAW / "index" / symbol).glob("*.csv.gz")):
        rows += read_rows(p)
    a = np.array([[float(x) for x in r[:5]] for r in rows])
    a = a[np.argsort(a[:, 0])]
    a = a[np.concatenate([[True], np.diff(a[:, 0]) > 0])]
    return a[:, 0].astype(np.int64), a[:, 2], a[:, 1], a[:, 4]


def hour_series(cur: str, only_cap_hours: bool = False):
    """Hourly log returns and the volatility index at each hour's start, on one grid.

    The cap study's bars (read in place) cover its 102 weeks; Coinbase hourly candles extend the grid back
    to the index's first hour unless `only_cap_hours`. Returns (hours as ms, returns, dvol at the hour's
    start); a missing return or index value is NaN.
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
    """Every day of the six-hours-before-expiry pull: (date, path), in order."""
    return [(datetime.strptime(p.name[:10], "%Y-%m-%d").replace(tzinfo=timezone.utc), p)
            for p in sorted((RAW / "short" / cur).glob("*.csv.gz"))]

"""This module fits the smile to the raw option trades, one fit a day and one fit an hour, and measures the quote ages.

The daily fits use the trades from 12:00 to 14:00 UTC of each day, for the weekly and monthly expiry classes. The
hourly fits use the weekly class on the days that were pulled whole. The quote age is the gap between two
consecutive near-the-money trades of the weekly class. It shows how long the tape goes without a new quote.

This module reads the raw files only through `opts.io`. The `smiles` stage of `run.py` calls `daily`,
`hourly` and `write`. `opts.stage_bounds` and `opts.stage_house` read the files that `write` makes.
"""

import csv
from datetime import timedelta

import numpy as np

from opts import io
from opts.common import HOUR_MS
from opts.smile import YEAR_MS, fit, moneyness, parse, tenor_class

SNAP_FROM, SNAP_TO = 12 * HOUR_MS, 14 * HOUR_MS  # The daily window, in milliseconds after midnight UTC.


def _group(ts, names, iv, idx, amt, lo, hi):
    """Returns the trades in the time range from `lo` up to but not including `hi`, grouped by expiry class and expiry.

    The result is `{(class, expiry): array}`. Each row of an array is `(strike, index, iv, T, amount, ts)`, where `T`
    is the years from the trade to the expiry. The class comes from `tenor_class`, read at the range's midpoint.
    The function drops a trade whose instrument name does not parse and a trade whose expiry is in no class.
    """
    sel = np.nonzero((ts >= lo) & (ts < hi))[0]
    mid = (lo + hi) // 2
    groups = {}
    for i in sel:
        p = parse(names[i])
        if p is None:
            continue
        cls = tenor_class(p[0], mid)
        if cls:
            groups.setdefault((cls, p[0]), []).append((p[1], idx[i], iv[i], (p[0] - ts[i]) / YEAR_MS, amt[i], ts[i]))
    return {k: np.array(v) for k, v in groups.items()}


def fit_group(arr):
    """Returns the fit of one expiry's trades, which `fit` returns, or `None` when the trades cannot fix the smile.

    Each row of `arr` is `(strike, index, iv, T, amount, ts)`. The weight of a trade is the square root of its
    amount, with the amount capped at 5.
    """
    w = np.minimum(arr[:, 4], 5.0) ** 0.5
    return fit(arr[:, 0], arr[:, 1], arr[:, 2], arr[:, 3], w)


def daily(cur: str):
    """Returns one fit for each day and expiry class, as dicts, from the trades from 12:00 to 14:00 UTC.

    The field `t_days` is the mean days to expiry of the group's trades. The field `spot` is the group's median index.
    The field `n` is the number of trades that the fit used. A group that `fit_group` cannot fit has no row.
    """
    out = []
    for day, path in io.trades_days(cur):
        ts, names, iv, idx, amt = io.trades(path)
        if not len(ts):
            continue
        base = int(day.timestamp() * 1000)
        for (cls, exp), arr in _group(ts, names, iv, idx, amt, base + SNAP_FROM, base + SNAP_TO).items():
            f = fit_group(arr)
            if f:
                out.append({"date": f"{day:%Y-%m-%d}", "cls": cls, "expiry_ms": exp,
                            "t_days": float(np.mean(arr[:, 3]) * 365.0), "spot": float(np.median(arr[:, 1])),
                            "n": f[4], "atm": f[0], "skew": f[1], "curv": f[2], "rmse": f[3]})
    return out


def hourly(cur: str):
    """Returns `(fits, ages)` for the days that were pulled whole.

    A day was pulled whole when its trades span at least 20 hours. The first list has one fit for each hour and weekly
    expiry. The second list has the age of each near-the-money
    quote of the weekly class, as the gap in seconds from one trade to the next, with the date and the hour of the day
    of the earlier trade. A trade is near the money when its moneyness is at most 1 in absolute value, at the median
    volatility of its expiry's trades that day. A day with five or fewer such trades has no ages.
    """
    fits, ages = [], []
    for day, path in io.trades_days(cur):
        ts, names, iv, idx, amt = io.trades(path)
        base = int(day.timestamp() * 1000)
        if not len(ts) or ts.max() - ts.min() < 20 * HOUR_MS:
            continue
        for h in range(24):
            lo = base + h * HOUR_MS
            for (cls, exp), arr in _group(ts, names, iv, idx, amt, lo, lo + HOUR_MS).items():
                f = fit_group(arr) if cls == "weekly" else None
                if f:
                    fits.append({"ts_ms": lo, "expiry_ms": exp, "atm": f[0], "skew": f[1], "curv": f[2], "n": f[4]})
        near = []
        for (cls, exp), arr in _group(ts, names, iv, idx, amt, base, base + 24 * HOUR_MS).items():
            if cls != "weekly":
                continue
            atm = float(np.median(arr[:, 2]))
            m = moneyness(arr[:, 0], arr[:, 1], atm, arr[:, 3])
            near += list(arr[np.abs(m) <= 1.0, 5])
        near = np.sort(np.array(near))
        if len(near) > 5:
            ages += [{"date": f"{day:%Y-%m-%d}", "gap_s": float(g) / 1000.0, "hour": int(((a - base) // HOUR_MS))}
                     for a, g in zip(near[:-1], np.diff(near))]
    return fits, ages


def write(path, rows):
    """Writes `rows`, a non-empty list of dicts with the same keys, as a CSV file at `path`."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)

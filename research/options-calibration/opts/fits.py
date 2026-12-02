"""Daily and hourly smile fits over the raw trades, and the quote ages the tape shows."""

import csv
from datetime import timedelta

import numpy as np

from opts import io
from opts.common import HOUR_MS
from opts.smile import YEAR_MS, fit, moneyness, parse, tenor_class

SNAP_FROM, SNAP_TO = 12 * HOUR_MS, 14 * HOUR_MS  # the daily window, UTC


def _group(ts, names, iv, idx, amt, lo, hi):
    """Trades in [lo, hi) grouped by expiry class and expiry: {(cls, expiry): arrays}."""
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
    """Fit one expiry's trades (strike, index, iv, T, amount, ts); weights are size-capped."""
    w = np.minimum(arr[:, 4], 5.0) ** 0.5
    return fit(arr[:, 0], arr[:, 1], arr[:, 2], arr[:, 3], w)


def daily(cur: str):
    """One fit a day and tenor class from the 12:00 to 14:00 UTC window; rows as dicts."""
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
    """On the days fetched whole: a fit an hour for the weekly class, and the ages of its near-ATM quotes."""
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
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)

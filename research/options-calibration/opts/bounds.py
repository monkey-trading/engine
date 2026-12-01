"""The smile's bounds from history: level, step and staleness, and how often each would have bound."""

import numpy as np

QUANTILES = (0.0, 0.001, 0.01, 0.05, 0.5, 0.95, 0.99, 0.999, 1.0)


def quantiles(x, qs=QUANTILES):
    x = np.asarray(x, float)
    return {f"q{q * 100:g}": float(np.quantile(x, q)) for q in qs}


def level_hits(levels, floors, ceilings):
    """Share of observations below each floor and above each ceiling."""
    x = np.asarray(levels, float)
    return ([(f, float(np.mean(x < f))) for f in floors], [(c, float(np.mean(x > c))) for c in ceilings])


def round_down(x, step):
    return float(np.floor(x / step) * step)


def round_up(x, step):
    return float(np.ceil(x / step) * step)


def changes(values, w, ts=None, spacing=None):
    """|change| over w samples; with `ts` and `spacing` (same unit), only over windows with no missing bucket."""
    v = np.asarray(values, float)
    d = np.abs(v[w:] - v[:-w])
    if ts is not None:
        t = np.asarray(ts)
        d = d[(t[w:] - t[:-w]) == w * spacing]
    return d


def step_table(values, spacing, windows, qs=(0.5, 0.9, 0.99, 0.999, 0.9999, 1.0), ts=None, ts_step=None):
    """Quantiles of |change| over each window (in samples), for a series sampled every `spacing`; `ts` and
    `ts_step` (the bucket length in the units of `ts`) drop windows that span a missing bucket."""
    v = np.asarray(values, float)
    out = {}
    for w in windows:
        if len(v) <= w:
            continue
        d = changes(v, w, ts, ts_step)
        out[w * spacing] = {f"q{q * 100:g}": float(np.quantile(d, q)) for q in qs} | {"n": int(len(d))}
    return out


def regress_beta(y, x):
    """Slope of y on x through the origin and the standard deviation of the residual."""
    y, x = np.asarray(y, float), np.asarray(x, float)
    b = float(np.dot(x, y) / np.dot(x, x))
    return b, float(np.std(y - b * x))


def gap_table(gaps_s, limits_s):
    g = np.asarray(gaps_s, float)
    return [(lim, float(np.mean(g > lim)), int((g > lim).sum())) for lim in limits_s]


def same_expiry_changes(rows, cls, key):
    """Day-to-day changes of a fitted parameter for the same expiry: [(date, change)]."""
    by = {}
    for r in rows:
        if r["cls"] == cls:
            by.setdefault(r["expiry_ms"], []).append(r)
    out = []
    for lst in by.values():
        lst.sort(key=lambda r: r["date"])
        for a, b in zip(lst[:-1], lst[1:]):
            if _days(a["date"], b["date"]) == 1:
                out.append((b["date"], float(b[key]) - float(a[key])))
    return out


def _days(a, b):
    from datetime import date

    return (date.fromisoformat(b) - date.fromisoformat(a)).days

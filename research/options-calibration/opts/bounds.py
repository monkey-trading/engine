"""This module computes the statistics behind the smile's bounds on level, step and staleness.

It also computes how often each bound would have been reached. The functions work on arrays of observations, such as
quantiles, changes over a window, gaps and fitted parameters. They are pure.

This module does not read data or write results. `opts.stage_bounds` reads the data, calls these functions and writes
the results.
"""

import numpy as np

QUANTILES = (0.0, 0.001, 0.01, 0.05, 0.5, 0.95, 0.99, 0.999, 1.0)


def quantiles(x, qs=QUANTILES):
    """Returns the quantiles `qs` of `x`, keyed `q0`, `q0.1` and so on, by the quantile in percent."""
    x = np.asarray(x, float)
    return {f"q{q * 100:g}": float(np.quantile(x, q)) for q in qs}


def level_hits(levels, floors, ceilings):
    """Returns the share of the observations below each floor and above each ceiling.

    The result is a pair of lists. The first holds a `(floor, share below it)` pair for each floor. The second
    holds a `(ceiling, share above it)` pair for each ceiling.
    """
    x = np.asarray(levels, float)
    return ([(f, float(np.mean(x < f))) for f in floors], [(c, float(np.mean(x > c))) for c in ceilings])


def round_down(x, step):
    """Returns `x` rounded down to a multiple of `step`."""
    return float(np.floor(x / step) * step)


def round_up(x, step):
    """Returns `x` rounded up to a multiple of `step`."""
    return float(np.ceil(x / step) * step)


def changes(values, w, ts=None, spacing=None):
    """Returns the absolute changes over `w` samples.

    When `ts` and `spacing` are given, they must be in the same unit. The result then keeps only the windows whose
    timestamps are exactly `w * spacing` apart, which are the windows with no missing bucket.
    """
    v = np.asarray(values, float)
    d = np.abs(v[w:] - v[:-w])
    if ts is not None:
        t = np.asarray(ts)
        d = d[(t[w:] - t[:-w]) == w * spacing]
    return d


def step_table(values, spacing, windows, qs=(0.5, 0.9, 0.99, 0.999, 0.9999, 1.0), ts=None, ts_step=None):
    """Returns the quantiles of the absolute change over each window, for a series that is sampled every `spacing`.

    Each window in `windows` is a number of samples. The result maps the window's length, `w * spacing`, to its
    quantiles and to the number of changes, `n`. A window is skipped when the series has no more than `w` samples.
    The arguments `ts` and `ts_step` drop the windows that span a missing bucket. The argument `ts_step` is the
    bucket's length in the unit of `ts`.
    """
    v = np.asarray(values, float)
    out = {}
    for w in windows:
        if len(v) <= w:
            continue
        d = changes(v, w, ts, ts_step)
        out[w * spacing] = {f"q{q * 100:g}": float(np.quantile(d, q)) for q in qs} | {"n": int(len(d))}
    return out


def regress_beta(y, x):
    """Returns the slope of `y` on `x` through the origin, and the standard deviation of the residual."""
    y, x = np.asarray(y, float), np.asarray(x, float)
    b = float(np.dot(x, y) / np.dot(x, x))
    return b, float(np.std(y - b * x))


def gap_table(gaps_s, limits_s):
    """Returns a `(limit, share of gaps above it, number of gaps above it)` triple for each limit in `limits_s`."""
    g = np.asarray(gaps_s, float)
    return [(lim, float(np.mean(g > lim)), int((g > lim).sum())) for lim in limits_s]


def same_expiry_changes(rows, cls, key):
    """Returns the day-to-day changes of the fitted parameter `key` for the same expiry, as `(date, change)` pairs.

    Only the rows of the class `cls` count. The function sorts the rows of one expiry by date and pairs each row
    with the next one when they are exactly one day apart. It dates each change with the later row's date.
    """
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
    """Returns the number of days from the ISO date `a` to the ISO date `b`."""
    from datetime import date

    return (date.fromisoformat(b) - date.fromisoformat(a)).days

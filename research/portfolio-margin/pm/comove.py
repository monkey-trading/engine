"""This module measures how the launch markets move together, for every pair of markets and at several scales.

Each pair and scale gets three figures.

- `n` is the number of observations. A pair with fewer than `MIN_OBS` observations gets no other figure.
- The body correlation is the correlation after each series is clipped at its 1st and 99th percentiles, so
  that a few jumps do not set it.
- The tail dependence is the chance that one series is in its own tail on the same side, given that the other
  is. The tail is 5% of observations, and 10% for the closures, which are fewer. Under independence the chance
  equals the tail share.

The scales are the following.

- One hour is the cap study's hourly returns, over the hours in which both markets are open.
- One day is the close-to-close returns from 2016, over the dates on which both markets have a close.
- A closure is the gap over a closure of one kind, which is the log return from the last close to the
  reopening's open. The module matches the gaps of the two markets by a key that depends on the kind.
  A weekend gap, of 40 hours or more, is matched by the week of its last open hour. A closure of 3 hours to
  under 40 hours is matched by the day of its last open hour. A daily break, of under 3 hours, is matched by
  its reopening hour.

`lags` reads whether a member of a candidate group follows another. It gives the correlation of one member's
return with the other's, at the same time and at hourly and daily lags in both directions.

This module does not fit the groups' loadings or shocks, which `calibrate` does.
"""

import numpy as np

from pm import daily
from pm.hourly import Hourly
from pm.stats import coexceed, corr, winsor

MIN_OBS = 30
KEY = {"weekend": lambda last, reopen: last // 168, "closure": lambda last, reopen: last // 24, "break": lambda last, reopen: reopen}


def closure_table(hr: Hourly) -> dict[tuple[str, str], dict[int, float]]:
    """Returns the gaps of each market and closure kind, by their matching key.

    A key that two closures of one market share keeps the first closure's gap.
    """
    out = {}
    for s in hr.symbols:
        for kind, last, reopen, gap in hr.closure_gaps(s):
            out.setdefault((s, kind), {}).setdefault(KEY[kind](last, reopen), gap)
    return out


def pair_stats(a: np.ndarray, b: np.ndarray, p: float) -> dict:
    """Returns the number of observations, the body correlation and the tail dependence of two series.

    The tail share is `p`. With fewer than `MIN_OBS` observations, the correlation and the dependence are NaN.
    """
    n = len(a)
    if n < MIN_OBS:
        return {"n": n, "body": float("nan"), "tail": float("nan")}
    return {"n": n, "body": corr(winsor(a), winsor(b)), "tail": coexceed(a, b, p)}


def pairs(hr: Hourly) -> list[dict]:
    """Returns one row for each pair of launch markets, with the figures of each scale."""
    dates, dsyms, dx = daily.load()
    dcol = {s: i for i, s in enumerate(dsyms)}
    clos = closure_table(hr)
    rows = []
    syms = hr.symbols
    for i, a in enumerate(syms):
        for b in syms[i + 1 :]:
            row = {"a": a, "b": b}
            ra, rb = hr.hour_ret[:, hr.index[a]], hr.hour_ret[:, hr.index[b]]
            ok = np.isfinite(ra) & np.isfinite(rb)
            for k, v in pair_stats(ra[ok], rb[ok], 0.05).items():
                row[f"hour_{k}"] = v
            d = daily.returns(dx, [dcol[a], dcol[b]])
            for k, v in pair_stats(d[:, 0], d[:, 1], 0.05).items():
                row[f"day_{k}"] = v
            for kind in ("weekend", "closure", "break"):
                ga, gb = clos.get((a, kind), {}), clos.get((b, kind), {})
                keys = sorted(set(ga) & set(gb))
                for k, v in pair_stats(np.array([ga[x] for x in keys]), np.array([gb[x] for x in keys]), 0.10).items():
                    row[f"{kind}_{k}"] = v
            rows.append(row)
    return rows


def lags(hr: Hourly, groups: dict[str, list[str]]) -> list[dict]:
    """Returns the lagged correlations of each pair of members of each group.

    A lag of `k` hours correlates the first member's return with the second member's return `k` hours later,
    for `k` from -3 to 3. The daily lags run from -2 to 2. A negative lag means that the first member follows
    the second. An hourly correlation needs more than `MIN_OBS` observations.
    """
    dates, dsyms, dx = daily.load()
    dcol = {s: i for i, s in enumerate(dsyms)}
    rows = []
    for g, members in groups.items():
        for a in members:
            for b in members:
                if a >= b:
                    continue
                ra, rb = hr.hour_ret[:, hr.index[a]], hr.hour_ret[:, hr.index[b]]
                row = {"group": g, "a": a, "b": b}
                for k in range(-3, 4):
                    x, y = (ra[: len(ra) - k], rb[k:]) if k >= 0 else (ra[-k:], rb[: len(rb) + k])
                    ok = np.isfinite(x) & np.isfinite(y)
                    row[f"hour_lag{k:+d}"] = corr(x[ok], y[ok]) if ok.sum() > MIN_OBS else float("nan")
                d = daily.returns(dx, [dcol[a], dcol[b]])
                for k in range(-2, 3):
                    x, y = (d[: len(d) - k, 0], d[k:, 1]) if k >= 0 else (d[-k:, 0], d[: len(d) + k, 1])
                    row[f"day_lag{k:+d}"] = corr(x, y)
                rows.append(row)
    return rows


def group_summary(pairs: list[dict], groups: dict[str, list[str]]) -> list[dict]:
    """Returns the median of each scale's body correlation and tail dependence over a group's pairs.

    A group gets two rows. The `within` row covers the pairs with both markets in the group. The `to_others` row
    covers the pairs with exactly one market in the group. Each row also has the minimum of each figure and the
    number of pairs. The scales are the hour, the day, the weekend, the closure and the break.
    """
    rows = []
    where = {m: g for g, ms in groups.items() for m in ms}
    for g, members in groups.items():
        inside = [p for p in pairs if where.get(p["a"]) == g and where.get(p["b"]) == g]
        outside = [p for p in pairs if (where.get(p["a"]) == g) != (where.get(p["b"]) == g)]
        for label, sel in (("within", inside), ("to_others", outside)):
            row = {"group": g, "pairs": label, "count": len(sel)}
            for k in ("hour", "day", "weekend", "closure", "break"):
                for m in ("body", "tail"):
                    v = [p[f"{k}_{m}"] for p in sel if np.isfinite(p.get(f"{k}_{m}", float("nan")))]
                    row[f"{k}_{m}_median"] = float(np.median(v)) if v else float("nan")
                    row[f"{k}_{m}_min"] = float(np.min(v)) if v else float("nan")
            rows.append(row)
    return rows

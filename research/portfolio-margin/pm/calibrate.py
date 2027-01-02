"""This module fits each group's loadings and residual shocks, and its weekend shocks.

A loading measures how far a member's return moves when its group moves. A residual shock is a tail quantile
`q` of the part of a member's move over a horizon that its loading does not explain. The matched part of a
position has no net exposure to the group. The factor term is therefore zero there, and the residual shocks
are the grid's only term for a move.

The candidate groups are in `common.CANDIDATES`. For a group with members `m`, the module works as follows.

- The factor `f` is the equal-weighted mean of the members' returns. A member's loading is its regression
  slope on the factor, `beta_m = cov(r_m, f) / var(f)`, so the loadings average 1. Its residual is
  `e_m = r_m - beta_m f`.
- The hourly quantiles are the `q` quantile of `|f|` and of each `|e_m|`, over the hours in which every
  member was open in the cap study's hourly bars.
- A member's shock is its residual quantile, scaled to the horizon by `horizon.ratio` and divided by the
  close-out level and by the member's loading. The ratio is the move over the horizon against the move over
  the hour, from the 50 ms grids, and is at least the ratio of square-root time. Dividing by the close-out
  level means that the level's share of the requirement covers the move.
- The weekend shock of a member is the `q` quantile of its residual over the weekend gaps, which are the
  closures of 40 hours or more. The gap is not divided by the close-out level, because the weekend close-out
  compares equity with the requirement in full. The quantile is divided by the member's loading.
- The weekend shock uses the weekends of the cap study's 102-week window. It is raised where the daily history
  from 2016 has a wider tail of the member's residual. The multiplier, `tail_ratio_rho`, is the ratio of that
  tail over the history's Friday-to-Monday returns to the tail over the same returns in the window. It is at
  least 1.
- Every shock is rounded up to a tenth of a basis point.

This module does not decide which groups the proposal keeps, which `groups` does.
"""

import numpy as np

from pm import daily
from pm.comove import KEY
from pm.stats import quantile

# The number of steps of a tenth of a basis point in one unit of return. Shocks are rounded up to whole steps.
STORE = 1e5


def up(x: float, step: float = 1 / STORE) -> float:
    """Returns `x` rounded up to a multiple of `step`, ignoring an excess of up to 1e-9 steps."""
    return float(np.ceil(x / step - 1e-9) * step)


def fit(r: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Returns the factor, the loadings and the residuals of the members' returns `r`.

    `r` has one row for each observation and one column for each member.
    """
    f = r.mean(axis=1)
    beta = (r - r.mean(axis=0)).T @ (f - f.mean()) / ((f - f.mean()) ** 2).sum()
    return f, beta, r - np.outer(f, beta)


def hourly_fit(hr, members: list[str], q: float, scale: float, level: float) -> dict:
    """Returns the fit of `members` over the hours in which all of them were open.

    The fit has `hours`, the number of hours used. It has each member's `beta`, rounded to two decimals, and
    `beta_halves`, the loadings that the first and the second half of the hours give. It has `factor_hour` and
    `rho_hour`, the
    hourly `q` quantiles of the factor and of each residual. It has `rho`, each member's shock. It also has
    `r2`, the share of each member's variance that its loading explains.
    """
    hours, r = hr.joint_hours(members)
    f, beta, e = fit(r)
    half = len(r) // 2
    _, beta1, _ = fit(r[:half])
    _, beta2, _ = fit(r[half:])
    return {
        "hours": len(r),
        "beta": {m: round(float(b), 2) for m, b in zip(members, beta)},
        "beta_halves": {m: (round(float(a), 2), round(float(b), 2)) for m, a, b in zip(members, beta1, beta2)},
        "factor_hour": quantile(np.abs(f), q),
        "rho_hour": {m: quantile(np.abs(e[:, i]), q) for i, m in enumerate(members)},
        "rho": {m: up(quantile(np.abs(e[:, i]), q) * scale / level / abs(beta[i])) for i, m in enumerate(members)},
        "r2": {m: float(1 - e[:, i].var() / r[:, i].var()) for i, m in enumerate(members)},
    }


def weekend_events(hr, members: list[str]) -> np.ndarray:
    """Returns the weekend gaps of `members`, with one row for each week in which every member has one.

    Each column is one member. A week with two weekend gaps for a member counts its first.
    """
    gaps = []
    for m in members:
        d = {}
        for kind, last, reopen, gap in hr.closure_gaps(m):
            if kind == "weekend":
                d.setdefault(KEY[kind](last, reopen), gap)
        gaps.append(d)
    keys = sorted(set.intersection(*[set(d) for d in gaps])) if gaps else []
    return np.array([[d[k] for d in gaps] for k in keys]).reshape(len(keys), len(members))


def weekend_span(members: list[str], start: str, end: str) -> np.ndarray:
    """Returns the members' returns from a Friday close to the next Monday close, over the dates in `[start, end)`.

    Only dates on which every member has a close count. A return counts only when its two dates are a Friday and
    the Monday three days later.
    """
    import datetime as dt

    dates, syms, x = daily.load()
    cols = [syms.index(m) for m in members]
    idx = [i for i, d in enumerate(dates) if start <= d < end and np.isfinite(x[i, cols]).all()]
    rows = []
    for a, b in zip(idx[:-1], idx[1:]):
        da, db = dt.date.fromisoformat(dates[a]), dt.date.fromisoformat(dates[b])
        if da.weekday() == 4 and db.weekday() == 0 and (db - da).days == 3:
            rows.append(x[b, cols] - x[a, cols])
    return np.array(rows).reshape(len(rows), len(members))


def weekend_fit(hr, members, beta: dict, q: float, window=("2024-10-28", "2026-10-13")) -> dict:
    """Returns the weekend shocks of `members`, given their loadings `beta`.

    Returns only the number of `weeks` when fewer than 30 weeks have a weekend gap for every member. Otherwise
    the result also has each member's gap quantile `rho_gap`, its `tail_ratio_rho` and its shock `rho`. It also
    has `long_weeks` and `tail_ratio_factor`, which does not enter a shock. The two tail ratios compare the
    history from 2016 with `window`, the dates that the hourly bars cover.
    """
    g = weekend_events(hr, members)
    if len(g) < 30:
        return {"weeks": len(g)}
    b = np.array([beta[m] for m in members])
    f = g.mean(axis=1)
    e = g - np.outer(f, b)
    long_ = weekend_span(members, "2016-01-01", "2027-01-01")
    win = weekend_span(members, *window)
    fl, fw = long_.mean(axis=1), win.mean(axis=1)
    el, ew = long_ - np.outer(fl, b), win - np.outer(fw, b)
    ratio_f = max(1.0, quantile(np.abs(fl), q) / quantile(np.abs(fw), q))
    out = {
        "weeks": len(g),
        "long_weeks": len(long_),
        "tail_ratio_factor": ratio_f,
        "rho": {}, "rho_gap": {}, "tail_ratio_rho": {},
    }
    for i, m in enumerate(members):
        ratio = max(1.0, quantile(np.abs(el[:, i]), q) / quantile(np.abs(ew[:, i]), q))
        out["rho_gap"][m] = quantile(np.abs(e[:, i]), q)
        out["tail_ratio_rho"][m] = ratio
        out["rho"][m] = up(quantile(np.abs(e[:, i]), q) * ratio / abs(b[i]))
    return out

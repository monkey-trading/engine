"""This module holds the pure parts of the short-dated volatility study and of the study of the index's tails.

The short-dated part estimates the at-the-money level of a daily series in its last hours, and how that level
relates to the 30-day volatility index. The tail part counts how often the index's move over a horizon exceeded each
number of standard deviations of the volatility that the house would quote. The module also derives the price
floors from those counts.

This module does not read data or write results. `opts.stage_short` does that.
"""

import math

import numpy as np

from opts.house import ncdf

# The edges, in hours to the daily expiry, of the buckets. The first five buckets lie within the six hours before 08:00
# UTC, which the short pull fetches. The other buckets come from the other windows.
BUCKETS_H = (0.0, 0.5, 1.0, 2.0, 4.0, 6.0, 12.0, 18.0, 24.0)
KS = (0.25, 0.5, 0.75, 0.8, 0.85, 0.9, 0.95, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 3.5, 4.0)


def bucket_of(tte_h):
    """Returns the index of the bucket from `BUCKETS_H[i]` up to but not including `BUCKETS_H[i + 1]` that holds
    `tte_h` hours, or -1 outside them."""
    i = int(np.searchsorted(BUCKETS_H, tte_h, side="right")) - 1
    return i if 0 <= i < len(BUCKETS_H) - 1 else -1


def weighted_median(x, w):
    """Returns the smallest `x` at which the weights of the values up to it reach half of the total weight."""
    x, w = np.asarray(x, float), np.asarray(w, float)
    o = np.argsort(x)
    c = np.cumsum(w[o])
    return float(x[o][np.searchsorted(c, 0.5 * c[-1])])


def atm_estimate(strike, fwd, iv, t_years, weight, min_near=5, iterations=3):
    """Returns the ATM level as the weighted median IV of the trades within one standard deviation of the forward.

    The scale of the moneyness is the level itself. The function iterates to it, starting from the median of the
    nearest fifth of the trades, and never fewer than three. It returns `(level in vol points, number of trades used)`.
    It returns `None` in three cases. One is fewer than `min_near` trades with a positive IV. Another is fewer than
    `min_near` trades near the money. The last is only one strike among the trades near the money.

    This is a median and not a fit, because the last hours of a daily series hold only two or three strikes within
    a standard deviation.
    """
    strike, fwd, iv, t_years, weight = (np.asarray(a, float) for a in (strike, fwd, iv, t_years, weight))
    ok = np.isfinite(iv) & (iv > 0)
    strike, fwd, iv, t_years, weight = strike[ok], fwd[ok], iv[ok], t_years[ok], weight[ok]
    if len(iv) < min_near:
        return None
    raw = np.abs(np.log(strike / fwd))
    atm = float(np.median(iv[np.argsort(raw)[: max(3, len(iv) // 5)]]))
    sel = np.zeros(len(iv), bool)
    for _ in range(iterations):
        m = raw / (atm / 100.0 * np.sqrt(t_years))
        sel = m <= 1.0
        if sel.sum() < min_near or len(np.unique(strike[sel])) < 2:
            return None
        atm = weighted_median(iv[sel], weight[sel])
    return atm, int(sel.sum())


def pooled_shape(m, dev):
    """Returns the skew, the curvature and the number of observations used, in that order.

    Skew is in vol points per standard deviation of moneyness, and curvature is in vol points per its square. Both
    are fitted by least squares to the deviation `dev` of the IV from the day's ATM level, at the moneyness `m`,
    pooled over many days. The fit uses only the observations with `|m|` at most 2.5.
    """
    m, dev = np.asarray(m, float), np.asarray(dev, float)
    k = np.abs(m) <= 2.5
    a = np.stack([np.ones(k.sum()), m[k], m[k] ** 2], axis=1)
    beta = np.linalg.lstsq(a, dev[k], rcond=None)[0]
    return float(beta[1]), float(beta[2]), int(k.sum())


def tail_table(z, ks=KS):
    """Returns one row for each `k` in `ks`, with four figures.

    The fields `up` and `down` are the shares of the observations at or above `+k` and at or below `-k`. The field
    `normal_one_side` is the normal distribution's share on one side. The field `n` is the number of observations.
    The argument `z` is the move over the horizon, in standard deviations of the volatility that the house would have
    quoted.
    """
    z = np.asarray(z, float)
    return [{"k": k, "up": float(np.mean(z >= k)), "down": float(np.mean(z <= -k)),
             "normal_one_side": float(1.0 - ncdf(k)), "n": int(len(z))} for k in ks]


def vol_multiplier(z, q):
    """Returns the factor on the quoted volatility at which a normal's two-sided `q` quantile of the absolute move
    matches history's."""
    z = np.abs(np.asarray(z, float))
    target = math.sqrt(2.0) * _erfinv(q)
    return float(np.quantile(z, q) / target)


def _erfinv(y):
    """Returns the inverse error function of `y`, computed with 60 Newton steps on `math.erf`, starting from zero.

    The steps reach the precision of `math.erf` for each `y` up to at least 0.99999.
    """
    x = 0.0
    for _ in range(60):
        x -= (math.erf(x) - y) / (2.0 / math.sqrt(math.pi) * math.exp(-x * x))
    return x


def tail_floors(rows, side, margin=1.0, tick=0.001):
    """Returns the price floor at each `k` for one side, `"up"` or `"down"`, as `(k, floor)` pairs.

    Each floor is the share at that `k` times `margin`, rounded up to a multiple of `tick` and at least one tick. A
    floor never exceeds the one before it, so the floors never rise with `k`. A floor is the least probability that
    the house quotes for that side at the distance `k`, because history moved that far that often.
    """
    out, prev = [], 1.0
    for r in rows:
        f = r[side] * margin
        f = min(prev, max(tick, math.ceil(f / tick - 1e-9) * tick))
        out.append((r["k"], f))
        prev = f
    return out


def windows_sum(ret, h):
    """Returns the sums of every `h` consecutive returns that have no missing value, and the start index of each
    window."""
    r = np.asarray(ret, float)
    n = len(r) - h + 1
    cs = np.concatenate([[0.0], np.cumsum(np.nan_to_num(r, nan=0.0))])
    bad = np.concatenate([[0], np.cumsum(np.isnan(r))])
    ok = (bad[h:h + n] - bad[:n]) == 0
    idx = np.nonzero(ok)[0]
    return (cs[h:h + n] - cs[:n])[ok], idx

"""Short-dated volatility and the tails of the index's move, the pure parts.

The ATM level of a daily series in its last hours, how it relates to the 30-day volatility index, and how often
the index's move over a horizon exceeded each number of standard deviations of the volatility the house would quote.
"""

import math

import numpy as np

from opts.house import ncdf

# Hours to the daily expiry. The first five come from the six hours before 08:00 UTC; the rest from the other windows.
BUCKETS_H = (0.0, 0.5, 1.0, 2.0, 4.0, 6.0, 12.0, 18.0, 24.0)
KS = (0.25, 0.5, 0.75, 0.8, 0.85, 0.9, 0.95, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 3.5, 4.0)


def bucket_of(tte_h):
    """Index of the bucket [edge_i, edge_i+1) holding `tte_h` hours, or -1 outside them."""
    i = int(np.searchsorted(BUCKETS_H, tte_h, side="right")) - 1
    return i if 0 <= i < len(BUCKETS_H) - 1 else -1


def weighted_median(x, w):
    x, w = np.asarray(x, float), np.asarray(w, float)
    o = np.argsort(x)
    c = np.cumsum(w[o])
    return float(x[o][np.searchsorted(c, 0.5 * c[-1])])


def atm_estimate(strike, fwd, iv, t_years, weight, min_near=5, iterations=3):
    """The ATM level as the weighted median IV of trades within one standard deviation of the forward.

    The scale of the moneyness is the level itself, iterated from the median of the nearest fifth. Returns
    (level in vol points, trades used) or None with fewer than `min_near` trades near the money or one strike only.
    A median, not a fit: a daily series' last hours hold two or three strikes within a standard deviation.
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
    """Skew and curvature (vol points per standard deviation and per its square) of the IV's deviation from the
    day's ATM level, pooled over many days, by least squares on |m| <= 2.5; (skew, curvature, n)."""
    m, dev = np.asarray(m, float), np.asarray(dev, float)
    k = np.abs(m) <= 2.5
    a = np.stack([np.ones(k.sum()), m[k], m[k] ** 2], axis=1)
    beta = np.linalg.lstsq(a, dev[k], rcond=None)[0]
    return float(beta[1]), float(beta[2]), int(k.sum())


def tail_table(z, ks=KS):
    """For each k: the share of observations at or above +k, at or below -k, and the normal's share of either side.

    `z` is the move over the horizon in standard deviations of the volatility the house would have quoted.
    """
    z = np.asarray(z, float)
    return [{"k": k, "up": float(np.mean(z >= k)), "down": float(np.mean(z <= -k)),
             "normal_one_side": float(1.0 - ncdf(k)), "n": int(len(z))} for k in ks]


def vol_multiplier(z, q):
    """The factor on the quoted volatility under which a normal's two-sided `q` quantile of |move| matches history's."""
    z = np.abs(np.asarray(z, float))
    target = math.sqrt(2.0) * _erfinv(q)
    return float(np.quantile(z, q) / target)


def _erfinv(y):
    """Inverse error function by Newton's method on math.erf (enough digits for a quantile)."""
    x = 0.0
    for _ in range(60):
        x -= (math.erf(x) - y) / (2.0 / math.sqrt(math.pi) * math.exp(-x * x))
    return x


def tail_floors(rows, side, margin=1.0, tick=0.001):
    """The price floor at each k for one side ("up" or "down"): its share times `margin`, up to a tick, never rising with k.

    A floor is a probability the house will not quote below however far the strike is, since history moved that far.
    """
    out, prev = [], 1.0
    for r in rows:
        f = r[side] * margin
        f = min(prev, max(tick, math.ceil(f / tick - 1e-9) * tick))
        out.append((r["k"], f))
        prev = f
    return out


def windows_sum(ret, h):
    """Rolling sums of `h` consecutive returns and whether any was missing; (sums over complete windows, start index)."""
    r = np.asarray(ret, float)
    n = len(r) - h + 1
    cs = np.concatenate([[0.0], np.cumsum(np.nan_to_num(r, nan=0.0))])
    bad = np.concatenate([[0], np.cumsum(np.isnan(r))])
    ok = (bad[h:h + n] - bad[:n]) == 0
    idx = np.nonzero(ok)[0]
    return (cs[h:h + n] - cs[:n])[ok], idx

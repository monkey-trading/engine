"""This module prices yes/no bets on the index, and provides the strike ladder and the spread that go with them.

A contract pays 1 if the index settles at or above the strike. Its price is the probability of that outcome, read
from the house's smile (`opts.smile`) including the smile's slope. A binary bet is the limit of a tight call spread,
so the probability is `P = N(d2) - vega * dsigma/dK`.

The settlement is the average of the index over the last `w` years of the bet's life. The average's variance is
that of the index's move over `T - 2w/3` years, where `T` is the bet's remaining life.

This module does not derive the floor tables that `floored` reads. `opts.shortvol.tail_floors` computes them. It
also does not compute the quoted volatility level. `opts.quote` does that.
"""

import math

import numpy as np

from opts.house import M_CLAMP, ncdf

SQRT2PI = math.sqrt(2.0 * math.pi)


def npdf(x):
    return np.exp(-0.5 * np.square(x)) / SQRT2PI


def t_eff(t_years, window_years):
    """Returns the years whose variance an average over the last `window_years` of a life `t_years` has, `t - 2w/3`.

    A window longer than the life counts as the whole life, so the result is then `t/3`.
    """
    t, w = np.asarray(t_years, float), np.asarray(window_years, float)
    w = np.minimum(w, t)
    return t - 2.0 * w / 3.0


def price(spot, strike, atm, skew, curv, t_years, window_years=0.0, median=False):
    """Returns the probability of settling at or above `strike`, on the smile, with no carry, spread or floor.

    The inputs `atm`, `skew` and `curv` are the smile's parameters in volatility points.

    The options' price is risk neutral and the index is a martingale, so the log of the index drifts by minus half
    the variance. With `median` set, the log does not drift. The normal term for a strike at the index is then one
    half. Tables of a move measured against its own median use that convention.

    The smile is read at `m = ln(K/S) / (atm sqrt(T'))`, where `T'` is the average's effective life. The code clips
    `m` to plus or minus `M_CLAMP`, as the options' price does. The smile's slope is dropped where `m` is beyond the
    clip, and where the volatility is at its floor of 5 volatility points, because the smile is flat there.
    """
    spot, strike = np.asarray(spot, float), np.asarray(strike, float)
    te = np.maximum(t_eff(t_years, window_years), 1e-12)
    root = np.sqrt(te)
    m_raw = np.log(strike / spot) / (atm / 100.0 * root)
    m = np.clip(m_raw, -M_CLAMP, M_CLAMP)
    sig = np.maximum(atm + skew * m + curv * m * m, 5.0) / 100.0
    s = sig * root
    d1 = (np.log(spot / strike) + 0.5 * s * s) / s
    d2 = d1 - s
    inside = (np.abs(m_raw) < M_CLAMP) & ((atm + skew * m + curv * m * m) > 5.0)
    dsig_dk = np.where(inside, (skew + 2.0 * curv * m) / 100.0 / (strike * atm / 100.0 * root), 0.0)
    vega = spot * npdf(d1) * root
    return np.clip(ncdf(d2 + (0.5 * s if median else 0.0)) - vega * dsig_dk, 0.0, 1.0)


def delta_per_bp(spot, strike, atm, skew, curv, t_years, window_years=0.0, bp=1.0, median=False):
    """Returns the price's change for an index move of `bp` basis points up, as a probability."""
    up = price(np.asarray(spot, float) * (1 + bp / 1e4), strike, atm, skew, curv, t_years, window_years, median)
    return up - price(spot, strike, atm, skew, curv, t_years, window_years, median)


def distance_sd(spot, strike, atm, t_years, window_years=0.0):
    """Returns the strike's signed distance from the index, in standard deviations of the average's effective life.

    The distance is positive for a strike above the index. The effective life is the one that `t_eff` gives.
    """
    return np.log(np.asarray(strike, float) / spot) / (atm / 100.0 * np.sqrt(np.maximum(t_eff(t_years, window_years), 1e-12)))


def floor_at(z, floors):
    """Returns the up and down floors at the distance `z`, using the absolute value of `z`.

    The table `floors` is `{"up": [(k, floor)], "down": [(k, floor)]}`, with `k` ascending. The floor is a
    straight line between the table's points. Inside the first `k`, the floor holds the first point's value, so that a
    price never rises with the strike. Beyond the last point, it holds the last point's value.
    """
    k = np.abs(np.asarray(z, float))
    return (np.interp(k, [a for a, _ in floors["up"]], [b for _, b in floors["up"]]),
            np.interp(k, [a for a, _ in floors["down"]], [b for _, b in floors["down"]]))


def apply_floors(p, z, up, dn):
    """Clamps a yes probability `p` to the floors at the signed distance `z`, which is positive above the index.

    The yes price of a strike at or above the index is at least `up`. The yes price of a strike below the index is
    at most one less `dn`.
    """
    return np.where(np.asarray(z, float) >= 0, np.maximum(p, up), np.minimum(p, 1.0 - dn))


def floored(p, z, floors):
    """Clamps a probability to the tail floors at the strike's distance.

    No side is worth less than the share of history that moved that far in the direction that pays it. The argument
    `z` is the strike's signed distance from the index, positive above it. The argument `floors` is the table that
    `floor_at` reads.
    """
    up, dn = floor_at(z, floors)
    return apply_floors(np.asarray(p, float), z, up, dn)


LIFE_KNOTS_H = (1.0, 24.0, 168.0)  # The lives, in hours, that the hourly, daily and weekly floor tables belong to.


def life_weights(hours_left):
    """Returns the weights of the hourly, daily and weekly floor tables for a bet with `hours_left` of life.

    A life of one hour or less puts all of the weight on the hourly table. A life of one week or more puts all of
    it on the weekly table. Between two of these lives, the weights change in a straight line in the logarithm of the
    life, so that a floor moves smoothly as the life runs out.
    """
    lt = np.log(np.clip(np.asarray(hours_left, float), LIFE_KNOTS_H[0], LIFE_KNOTS_H[-1]))
    k = np.log(LIFE_KNOTS_H)
    # The hourly table's weight. It is 1 at an hour and 0 at a day.
    below = np.clip((k[1] - lt) / (k[1] - k[0]), 0.0, 1.0)
    # The weekly table's weight. It is 0 at a day and 1 at a week.
    above = np.clip((lt - k[1]) / (k[2] - k[1]), 0.0, 1.0)
    return below, 1.0 - below - above, above


def floored_by_life(p, z, hours_left, tables):
    """Clamps `p` like `floored`, with the floors of the three tables blended by the life left.

    The blend uses the weights of `life_weights`. The argument `tables` maps "hourly", "daily" and "weekly" to
    their floor tables.
    """
    wh, wd, ww = life_weights(hours_left)
    up = dn = 0.0
    for w, name in ((wh, "hourly"), (wd, "daily"), (ww, "weekly")):
        u, d = floor_at(z, tables[name])
        up, dn = up + w * u, dn + w * d
    return apply_floors(np.asarray(p, float), z, up, dn)


STEPS = (1.0, 2.0, 2.5, 5.0)


def round_step(x):
    """Returns the number nearest `x`, in logarithmic distance, in the progression 1, 2, 2.5 and 5 times a power of ten.

    Raises `ValueError` when `x` is not positive.
    """
    if not x > 0:
        raise ValueError("step must be positive")
    e = math.floor(math.log10(x))
    cands = [s * 10.0 ** k for k in (e - 1, e, e + 1) for s in STEPS]
    return min(cands, key=lambda c: abs(math.log(c / x)))


def ladder(spot, step, half_rungs):
    """Returns the strikes of a ladder of round numbers around the index.

    The strikes are the multiples of `step` from `half_rungs` below the multiple at or under the index to
    `half_rungs` above it. The ladder therefore has `2 * half_rungs + 1` rungs.
    """
    base = math.floor(spot / step)
    return [(base + i) * step for i in range(-half_rungs, half_rungs + 1)]


def lag_spread(delta_bp, lag_bps):
    """Returns the spread that covers what a client could win by acting on an index move that the house has not priced.

    The spread is the width between the price a client pays and the price the client sells back at. The client
    pays half of the width on the way in. That half must equal the delta per basis point, `delta_bp`, times the
    move in basis points, `lag_bps`, by which the price can lag the index.
    """
    return 2.0 * np.abs(delta_bp) * lag_bps

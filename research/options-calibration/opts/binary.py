"""Binary options: the price of a yes/no bet on the index at expiry, the strike ladder and the spread.

A contract pays 1 if the index settles at or above the strike. Its price is the probability, read from the
house's smile (opts.smile) including its slope: a binary is the limit of a tight call spread, so
P = N(d2) - vega * dsigma/dK. The settlement is an average of the index over the last `w` of the bet's life, whose
variance is that of the index's move over `T - 2w/3`.
"""

import math

import numpy as np

from opts.house import M_CLAMP, ncdf

SQRT2PI = math.sqrt(2.0 * math.pi)


def npdf(x):
    return np.exp(-0.5 * np.square(x)) / SQRT2PI


def t_eff(t_years, window_years):
    """Years whose variance an average over the last `window` of a life `t` has: t - 2w/3 (the whole life if shorter)."""
    t, w = np.asarray(t_years, float), np.asarray(window_years, float)
    w = np.minimum(w, t)
    return t - 2.0 * w / 3.0


def price(spot, strike, atm, skew, curv, t_years, window_years=0.0, median=False):
    """Probability of settling at or above `strike`, on the smile (vol points), no carry, no spread, no floor.

    The options' price is risk neutral, the index a martingale, so the log of the index drifts by minus half the variance. With
    `median` the log does not drift and a strike at the index is worth one half: the convention of a move measured against its
    own median, which the tail tables use.

    The smile is read at m = ln(K/S) / (atm sqrt(T')) with T' the average's effective life, clipped to
    +-M_CLAMP as the options' price does, and its slope is dropped beyond the clip where it is flat.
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
    """The price's change for an index move of `bp` basis points up (units of price, a probability)."""
    up = price(np.asarray(spot, float) * (1 + bp / 1e4), strike, atm, skew, curv, t_years, window_years, median)
    return up - price(spot, strike, atm, skew, curv, t_years, window_years, median)


def distance_sd(spot, strike, atm, t_years, window_years=0.0):
    """The strike's distance from the index in standard deviations of the bet's remaining life."""
    return np.log(np.asarray(strike, float) / spot) / (atm / 100.0 * np.sqrt(np.maximum(t_eff(t_years, window_years), 1e-12)))


def floor_at(z, floors):
    """The up and down floors at signed distances `z` (in absolute value) from one table `floors` = {"up": [(k, floor)], "down": ...}
    with k ascending: straight between its points, and held at its first value inside the first k so that a price never rises with
    the strike."""
    k = np.abs(np.asarray(z, float))
    return (np.interp(k, [a for a, _ in floors["up"]], [b for _, b in floors["up"]]),
            np.interp(k, [a for a, _ in floors["down"]], [b for _, b in floors["down"]]))


def apply_floors(p, z, up, dn):
    """Clamp a yes probability `p` to floors at signed distance `z` (positive above the index): the yes price of a strike above the
    index is at least `up`, that of a strike below it at most one less `dn`."""
    return np.where(np.asarray(z, float) >= 0, np.maximum(p, up), np.minimum(p, 1.0 - dn))


def floored(p, z, floors):
    """Clamp a probability to the tail floor of its distance: no side is worth less than the share of history that moved that far in
    the direction that pays it. `z` is the strike's signed distance from the index (positive above it) and `floors` the table
    {"up": [(k, floor)], "down": [...]} of `floor_at`."""
    up, dn = floor_at(z, floors)
    return apply_floors(np.asarray(p, float), z, up, dn)


LIFE_KNOTS_H = (1.0, 24.0, 168.0)  # the lives the hourly, daily and weekly floor tables belong to


def life_weights(hours_left):
    """Weights of the hourly, daily and weekly tables for a bet with `hours_left` of life: all on the hourly table at an hour or
    less and the weekly at a week or more, and between two knots a straight line in the log of the life, so that a floor moves smoothly
    as the life runs out."""
    lt = np.log(np.clip(np.asarray(hours_left, float), LIFE_KNOTS_H[0], LIFE_KNOTS_H[-1]))
    k = np.log(LIFE_KNOTS_H)
    below = np.clip((k[1] - lt) / (k[1] - k[0]), 0.0, 1.0)  # the hourly table's weight, from 1 at an hour to 0 at a day
    above = np.clip((lt - k[1]) / (k[2] - k[1]), 0.0, 1.0)  # the weekly table's weight, from 0 at a day to 1 at a week
    return below, 1.0 - below - above, above


def floored_by_life(p, z, hours_left, tables):
    """`floored` with the floors of the tables blended by the life left (`life_weights`). `tables` maps "hourly", "daily" and
    "weekly" to their floors."""
    wh, wd, ww = life_weights(hours_left)
    up = dn = 0.0
    for w, name in ((wh, "hourly"), (wd, "daily"), (ww, "weekly")):
        u, d = floor_at(z, tables[name])
        up, dn = up + w * u, dn + w * d
    return apply_floors(np.asarray(p, float), z, up, dn)


STEPS = (1.0, 2.0, 2.5, 5.0)


def round_step(x):
    """The round number nearest `x` in the 1, 2, 2.5, 5 progression (in log distance)."""
    if not x > 0:
        raise ValueError("step must be positive")
    e = math.floor(math.log10(x))
    cands = [s * 10.0 ** k for k in (e - 1, e, e + 1) for s in STEPS]
    return min(cands, key=lambda c: abs(math.log(c / x)))


def ladder(spot, step, half_rungs):
    """Round-number strikes around the index: the multiples of `step` from `half_rungs` below the one at or under the
    index to `half_rungs` above it, so the ladder has 2 * half_rungs + 1 rungs."""
    base = math.floor(spot / step)
    return [(base + i) * step for i in range(-half_rungs, half_rungs + 1)]


def lag_spread(delta_bp, lag_bps):
    """The spread, as a width between the price a client pays and the price the client sells back at, that covers what the client could win
    by acting on an index move the house has not yet priced: the client pays half the width on the way in, and that half must equal
    delta per basis point times the move the price can lag by (bps)."""
    return 2.0 * np.abs(delta_bp) * lag_bps

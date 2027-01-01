"""This module models the house's option book against client flow: its Greeks, its loss with no hedging and the caps
that bound it.

Prices are Black-76 on the spot, with no carry, under the house's smile (`opts.smile`). They are in units of the spot
at the start. The Greeks are bumped through the same pricing function that the shocks reprice with. A Greek and the
loss that it predicts therefore cannot disagree about the smile.

A path is one random book at one random state of the market:

- The smile state is a random historical day's fit. It has the ATM level, skew and curvature of the weekly and monthly
  classes.
- Three expiries are listed. The first is a weekly with 0.1 to 7 days left. The second is the next weekly, a week
  later. The third is a monthly with 7 to 45 days left.
- Each expiry has eight strikes, at 0.4, 0.8, 1.2 and 1.6 standard deviations either side of the forward at the time
  when the expiry was listed. Weeklies are listed 14 days before expiry and monthlies 45 days before. Puts are below
  the forward and calls are above it.
- Clients' trades are Poisson in number, with a log-normal size. Each trade buys with probability `buy_share`, and the
  house is short what clients buy. Trades are spread over expiries and strikes with the weights below, and over calls
  and puts by a per-path Beta tilt. A path's net exposure is whatever its random flow leaves.

The caller scales the book until the first of three caps binds. That book is the largest that clients could build
under the caps. Its loss over a horizon with no hedging comes from a random historical window of the spot's move and
the volatility index's move, plus residual shocks to each smile parameter.

This module does not choose the stress move or scale the book to the caps. `opts.stage_house` does both, and uses
`size_caps` for the per-unit caps.
"""

import math
from dataclasses import dataclass, field

import numpy as np

# The strikes in standard deviations, puts first and then calls.
M_GRID = np.array([-1.6, -1.2, -0.8, -0.4, 0.4, 0.8, 1.2, 1.6])
EXPIRY_W = np.array([0.45, 0.25, 0.30])
STRIKE_W = np.array([0.15, 0.20, 0.30, 0.35, 0.35, 0.30, 0.20, 0.15])
LIST_DAYS = (14.0, 14.0, 45.0)
CLASS_OF = (0, 0, 1)  # weekly, weekly, monthly
# The smile is held flat beyond this many standard deviations. The fit uses only trades within `FIT_RANGE` of 2.5
# standard deviations, so no trade has fitted the quadratic wing beyond it.
M_CLAMP = 3.0
_erf = np.vectorize(math.erf, otypes=[float])


def ncdf(x):
    """Returns the standard normal distribution function of `x`, element by element."""
    return 0.5 * (1.0 + _erf(np.asarray(x) / math.sqrt(2.0)))


def price(spot, atm, skew, curv, t_years, strike, is_call):
    """Returns Black-76 prices on the smile, with the arrays broadcast against each other.

    The volatility is read from the smile at the moneyness clipped to plus or minus `M_CLAMP`, and it is at least 5 vol
    points. An option that has expired, with `t_years` of zero or less, is worth its payoff.
    """
    t = np.maximum(t_years, 1e-9)
    m = np.clip(np.log(strike / spot) / (atm / 100.0 * np.sqrt(t)), -M_CLAMP, M_CLAMP)
    sig = np.maximum(atm + skew * m + curv * m * m, 5.0) / 100.0
    s = sig * np.sqrt(t)
    d1 = (np.log(spot / strike) + 0.5 * s * s) / s
    call = spot * ncdf(d1) - strike * ncdf(d1 - s)
    put = call - spot + strike
    val = np.where(is_call, call, put)
    pay = np.where(is_call, np.maximum(spot - strike, 0.0), np.maximum(strike - spot, 0.0))
    return np.where(t_years <= 0, pay, val)


@dataclass
class Mix:
    buy_share: float = 0.8  # The share of trades in which the client buys.
    trades: float = 60.0  # The mean number of trades in a book.
    size_sigma: float = 1.0  # The sigma of the log-normal distribution of a trade's size.
    call_tilt: tuple = (5.0, 5.0)  # The two shape parameters of the Beta distribution that draws the calls' weight.
    t_weekly_days: tuple = (0.1, 7.0)  # The range of days left of the first weekly.
    t_monthly_days: tuple = (7.0, 45.0)  # The range of days left of the monthly.


@dataclass
class Book:
    """The book of every path: 24 contracts each, with their strikes, years left, call flags, classes and the house's
    positions."""
    strike: np.ndarray
    t: np.ndarray
    is_call: np.ndarray
    cls: np.ndarray
    qty: np.ndarray  # The house's position in each contract. It is negative when the house is short.
    gross: np.ndarray  # The contracts that clients traded, in absolute size.
    # The smile parameters `atm`, `skew` and `curv` of each expiry, each of shape (P, 3).
    state: dict = field(default_factory=dict)


def draw_book(rng, states, mix: Mix, paths: int) -> Book:
    """Returns `paths` random books, each from a state drawn at random from `states`.

    The argument `states` is an array of shape (N, 6) of historical `(atm_w, skew_w, curv_w, atm_m, skew_m, curv_m)`,
    the parameters of the weekly and monthly classes. The strikes are relative to the spot at the start, which is 1.
    They include the drift of the forward since each expiry was listed.
    """
    st = states[rng.integers(0, len(states), paths)]
    t_w1 = rng.uniform(*mix.t_weekly_days, paths)
    t_days = np.stack([t_w1, t_w1 + 7.0, rng.uniform(*mix.t_monthly_days, paths)], axis=1)  # Shape (P, 3).
    atm = np.stack([st[:, 0], st[:, 0], st[:, 3]], axis=1)
    k = np.empty((paths, 3, 8))
    for e in range(3):
        sd_list = atm[:, e] / 100.0 * math.sqrt(LIST_DAYS[e] / 365.0)
        drift = rng.standard_normal(paths) * (atm[:, e] / 100.0) * np.sqrt(np.maximum(LIST_DAYS[e] - t_days[:, e], 0.0) / 365.0)
        k[:, e, :] = np.exp(drift)[:, None] * np.exp(M_GRID[None, :] * sd_list[:, None])
    strike = k.reshape(paths, 24)
    t = np.repeat(t_days / 365.0, 8, axis=1)
    is_call = np.tile(M_GRID > 0, (paths, 3))
    cls = np.repeat(np.array(CLASS_OF), 8)[None, :].repeat(paths, 0)
    w_call = rng.beta(*mix.call_tilt, paths)
    sw = np.where(is_call, w_call[:, None], 1 - w_call[:, None]) * np.tile(STRIKE_W, 3)[None, :] * np.repeat(EXPIRY_W, 8)[None, :]
    sw = sw / sw.sum(axis=1, keepdims=True)
    n = rng.poisson(mix.trades - 1, paths) + 1
    qty = np.zeros((paths, 24))
    gross = np.zeros((paths, 24))
    for p in range(paths):
        idx = rng.choice(24, n[p], p=sw[p])
        size = rng.lognormal(0.0, mix.size_sigma, n[p])
        side = np.where(rng.random(n[p]) < mix.buy_share, 1.0, -1.0)  # +1 when the client buys.
        np.add.at(qty[p], idx, -side * size)
        np.add.at(gross[p], idx, size)
    return Book(strike, t, is_call, cls, qty, gross, {"atm": atm, "skew": np.stack([st[:, 1], st[:, 1], st[:, 4]], 1),
                                                       "curv": np.stack([st[:, 2], st[:, 2], st[:, 5]], 1)})


def value(book: Book, spot, atm, skew, curv, dt_years=0.0, qty=None):
    """Returns the value of the house's book for each path, in units of the starting spot.

    The smile parameters are per expiry, each of shape (P, 3). The argument `dt_years` is the time that has passed, and
    `qty` replaces the book's positions when it is given.
    """
    ex = lambda a: np.repeat(a, 8, axis=1)  # noqa: E731
    p = price(np.reshape(spot, (-1, 1)), ex(atm), ex(skew), ex(curv), book.t - dt_years, book.strike, book.is_call)
    return ((book.qty if qty is None else qty) * p).sum(axis=1)


def greeks(book: Book):
    """Returns the net delta, gamma and vega of the book at unit scale, in units of the starting spot.

    Delta is the change of the book's value per unit change of the spot. Gamma is the change in that delta for a 1%
    move of the spot. Vega is the change in value per ATM vol point, with all expiries shifted together.
    """
    s = book.state
    one = np.ones(len(book.strike))
    f = lambda sp, da=0.0: value(book, one * sp, s["atm"] + da, s["skew"], s["curv"])  # noqa: E731
    h = 0.005
    up, dn, mid = f(1 + h), f(1 - h), f(1.0)
    delta = (up - dn) / (2 * h)
    gamma = (up - 2 * mid + dn) / (h * h)
    return delta, gamma * 0.01, f(1.0, 1.0) - mid


def gross_vega(book: Book):
    """Returns the vega that clients traded with the house, for each path, at unit scale.

    It is the sum over the contracts of the contracts traded times the vega per vol point.
    """
    s = book.state
    ex = lambda a: np.repeat(a, 8, axis=1)  # noqa: E731
    base = price(1.0, ex(s["atm"]), ex(s["skew"]), ex(s["curv"]), book.t, book.strike, book.is_call)
    bump = price(1.0, ex(s["atm"] + 1.0), ex(s["skew"]), ex(s["curv"]), book.t, book.strike, book.is_call)
    return (book.gross * (bump - base)).sum(axis=1)


def pnl(book: Book, spot_ret, d_atm, d_skew, d_curv, horizon_years):
    """Returns the unit-scale profit or loss of each path over a horizon, in units of the starting spot.

    The book is repriced at the shocked spot and smile, with the time that is left after the horizon. The shocked ATM
    level is at least 5 vol points and the shocked curvature is at least 0.
    """
    s = book.state
    sp = np.exp(spot_ret)
    atm = np.maximum(s["atm"] + d_atm, 5.0)
    curv = np.maximum(s["curv"] + d_curv, 0.0)
    return value(book, sp, atm, s["skew"] + d_skew, curv, horizon_years) - value(book, 1.0 + 0 * sp, s["atm"], s["skew"], s["curv"])


def windows(hours_ret, dvol_open, h):
    """Returns the sum of the log returns over every window of `h` hours that has no gap, and the change of the index
    over it.

    A window has a gap when any of its returns is missing or the change of the index is not finite. The argument
    `dvol_open` has one more entry than `hours_ret`.
    """
    n = len(hours_ret) - h + 1
    cs = np.concatenate([[0.0], np.cumsum(np.nan_to_num(hours_ret, nan=0.0))])
    bad = np.concatenate([[0], np.cumsum(np.isnan(hours_ret))])
    r = cs[h:h + n] - cs[:n]
    ok = (bad[h:h + n] - bad[:n]) == 0
    d = dvol_open[h:h + n] - dvol_open[:n]
    ok &= np.isfinite(d)
    return r[ok], d[ok]


def size_caps(z_spot: float, z_vol: float):
    """Returns the per-unit caps on delta, gamma and vega, in that order.

    The caps give delta, gamma and vega an equal third of a unit loss at the stress move. The stress move is a spot
    move of `z_spot`, as a fraction, and a level move of `z_vol` vol points. The delta loss is delta times the
    spot move, so the delta cap is one third over the spot move. The gamma loss is half of gamma, which is per 1%
    of spot move, times the square of the spot move in percent, over 100. The vega loss is vega times the level
    move, so the vega cap is one third over the level move.
    """
    return (1 / (3 * z_spot), 200 / (3 * (100 * z_spot) ** 2), 1 / (3 * z_vol))

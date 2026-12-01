"""The house's option book against client flow: its Greeks, its hedging-free loss and the caps that bound it.

Prices are Black-76 on the spot (no carry) under the house's smile (opts.smile), in units of the spot at
the start. Greeks are bumped through the same pricing function the shocks reprice with, so a Greek and
the loss it predicts cannot disagree about the smile.

A path is one random book at one random state of the market:

- the smile state (ATM, skew, curvature of the weekly and monthly classes) is a random historical day's fit;
- three expiries are listed, a weekly with 0.1 to 7 days left, the next weekly a week later and a monthly
  with 7 to 45 days left, each with eight strikes at 0.4, 0.8, 1.2 and 1.6 standard deviations either side
  of the forward when it was listed (weeklies 14 days out, monthlies 45), puts below it and calls above;
- clients' trades are Poisson with a log-normal size, each buying with probability `buy_share` (the house
  is short what they buy), spread over expiries and strikes with the weights below, and over calls and puts
  by a per-path Beta tilt, so a path's net exposure is whatever its random flow leaves.

The book is then scaled until the first of the three caps binds, which is the largest book clients could
build under the caps; its loss over a horizon with no hedging comes from a random historical window of the
spot's move and the volatility index's, plus residual shocks to each smile parameter.
"""

import math
from dataclasses import dataclass, field

import numpy as np

M_GRID = np.array([-1.6, -1.2, -0.8, -0.4, 0.4, 0.8, 1.2, 1.6])  # puts, then calls
EXPIRY_W = np.array([0.45, 0.25, 0.30])
STRIKE_W = np.array([0.15, 0.20, 0.30, 0.35, 0.35, 0.30, 0.20, 0.15])
LIST_DAYS = (14.0, 14.0, 45.0)
CLASS_OF = (0, 0, 1)  # weekly, weekly, monthly
M_CLAMP = 3.0  # the smile is flat beyond this many standard deviations: a quadratic wing is not a market's
_erf = np.vectorize(math.erf, otypes=[float])


def ncdf(x):
    return 0.5 * (1.0 + _erf(np.asarray(x) / math.sqrt(2.0)))


def price(spot, atm, skew, curv, t_years, strike, is_call):
    """Black-76 on the smile; arrays broadcast. An expired option is worth its payoff."""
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
    buy_share: float = 0.8  # clients buying, of all trades
    trades: float = 60.0  # mean trades in a book
    size_sigma: float = 1.0  # log-normal sigma of a trade's size
    call_tilt: tuple = (5.0, 5.0)  # Beta of the calls' weight against puts'
    t_weekly_days: tuple = (0.1, 7.0)
    t_monthly_days: tuple = (7.0, 45.0)


@dataclass
class Book:
    """P paths of 24 contracts: strikes, years left, call flags, class of each, and the house's positions."""
    strike: np.ndarray
    t: np.ndarray
    is_call: np.ndarray
    cls: np.ndarray
    qty: np.ndarray  # the house's position in each contract, negative = short
    gross: np.ndarray  # contracts clients traded, in absolute size
    state: dict = field(default_factory=dict)  # per class (atm, skew, curv), shape (P, 2) each


def draw_book(rng, states, mix: Mix, paths: int) -> Book:
    """`states`: array (N, 6) of historical (atm_w, skew_w, curv_w, atm_m, skew_m, curv_m)."""
    st = states[rng.integers(0, len(states), paths)]
    t_w1 = rng.uniform(*mix.t_weekly_days, paths)
    t_days = np.stack([t_w1, t_w1 + 7.0, rng.uniform(*mix.t_monthly_days, paths)], axis=1)  # (P, 3)
    atm = np.stack([st[:, 0], st[:, 0], st[:, 3]], axis=1)
    skew_c = np.stack([st[:, 1], st[:, 4]], axis=1)
    k = np.empty((paths, 3, 8))
    for e in range(3):
        c = CLASS_OF[e]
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
    n = rng.poisson(mix.trades, paths) + 1
    qty = np.zeros((paths, 24))
    gross = np.zeros((paths, 24))
    for p in range(paths):
        idx = rng.choice(24, n[p], p=sw[p])
        size = rng.lognormal(0.0, mix.size_sigma, n[p])
        side = np.where(rng.random(n[p]) < mix.buy_share, 1.0, -1.0)  # +1: the client buys
        np.add.at(qty[p], idx, -side * size)
        np.add.at(gross[p], idx, size)
    return Book(strike, t, is_call, cls, qty, gross, {"atm": atm, "skew": np.stack([st[:, 1], st[:, 1], st[:, 4]], 1),
                                                       "curv": np.stack([st[:, 2], st[:, 2], st[:, 5]], 1)})


def value(book: Book, spot, atm, skew, curv, dt_years=0.0, qty=None):
    """The house book's value; smile parameters are per expiry, shape (P, 3)."""
    ex = lambda a: np.repeat(a, 8, axis=1)  # noqa: E731
    p = price(np.reshape(spot, (-1, 1)), ex(atm), ex(skew), ex(curv), book.t - dt_years, book.strike, book.is_call)
    return ((book.qty if qty is None else qty) * p).sum(axis=1)


def greeks(book: Book):
    """Net delta in dollars of the underlying, gamma as the change in that delta for a 1% move and vega per
    ATM vol point (all expiries shifted together), for the book at unit scale."""
    s = book.state
    one = np.ones(len(book.strike))
    f = lambda sp, da=0.0: value(book, one * sp, s["atm"] + da, s["skew"], s["curv"])  # noqa: E731
    h = 0.005
    up, dn, mid = f(1 + h), f(1 - h), f(1.0)
    delta = (up - dn) / (2 * h)
    gamma = (up - 2 * mid + dn) / (h * h)
    return delta, gamma * 0.01, f(1.0, 1.0) - mid


def gross_vega(book: Book):
    """Contracts traded times vega per vol point, summed: the vega clients traded with the house, unit scale."""
    s = book.state
    one = np.ones(len(book.strike))
    ex = lambda a: np.repeat(a, 8, axis=1)  # noqa: E731
    base = price(1.0, ex(s["atm"]), ex(s["skew"]), ex(s["curv"]), book.t, book.strike, book.is_call)
    bump = price(1.0, ex(s["atm"] + 1.0), ex(s["skew"]), ex(s["curv"]), book.t, book.strike, book.is_call)
    return (book.gross * (bump - base)).sum(axis=1) * one


def pnl(book: Book, spot_ret, d_atm, d_skew, d_curv, horizon_years):
    """Unit-scale P&L over a horizon: the book repriced at the shocked spot and smile with the time left."""
    s = book.state
    sp = np.exp(spot_ret)
    atm = np.maximum(s["atm"] + d_atm, 5.0)
    curv = np.maximum(s["curv"] + d_curv, 0.0)
    return value(book, sp, atm, s["skew"] + d_skew, curv, horizon_years) - value(book, 1.0 + 0 * sp, s["atm"], s["skew"], s["curv"])


def windows(hours_ret, dvol_open, h):
    """Every h-hour window with no gap: (sum of log returns, change of the index over it)."""
    n = len(hours_ret) - h + 1
    cs = np.concatenate([[0.0], np.cumsum(np.nan_to_num(hours_ret, nan=0.0))])
    bad = np.concatenate([[0], np.cumsum(np.isnan(hours_ret))])
    r = cs[h:h + n] - cs[:n]
    ok = (bad[h:h + n] - bad[:n]) == 0
    d = dvol_open[h:h + n] - dvol_open[:n]
    ok &= np.isfinite(d)
    return r[ok], d[ok]


def size_caps(z_spot: float, z_vol: float):
    """Per-unit caps that give delta, gamma and vega an equal third of a unit loss at the stress move
    (a spot move of `z_spot`, a fraction, and a level move of `z_vol` points): delta times the move,
    half of the gamma, as the change of delta in dollars per 1%, times the move in percent squared over 100, and vega times
    the level move."""
    return (1 / (3 * z_spot), 200 / (3 * (100 * z_spot) ** 2), 1 / (3 * z_vol))

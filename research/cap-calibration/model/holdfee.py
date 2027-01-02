"""Computes the profit fee that a class of short holds pays in expectation, with the spread inside the gain.

The house's income from the profit fee depends on how long clients hold positions and on the spread
that each fill pays. The model needs the expected fee for the flow that opens and closes within an hour.
This module builds the tables that give it.

The engine charges the profit fee on each close's realised PnL at the spread-adjusted fill prices
(`book` in `execution/book.rs`). The fee rate is the one that the position's hold sets. Take a
zero-edge position held `h` hours in a market whose hourly standard deviation is `sigma`. The client's
realised PnL per unit of notional is `sigma * sqrt(h) * Z - 2 s`, where `s` is the spread that each
fill pays. The expected fee is therefore

    fee(h) * sigma * sqrt(h) * psi(2 s / (sigma * sqrt(h))),    psi(u) = E[max(Z - u, 0)].

Weighted by notional over a class's holds, the expected fee is `sigma * T(2 s / sigma)`, where
`T(v) = E[fee(h) * sqrt(h) * psi(v / sqrt(h))]`. With no spread and a flat fee, the expected fee is
the flat fee times `sigma * E[sqrt(h)] / sqrt(2 pi)`. That is the expected gain that `GAIN_PER_SD`
gives in `model/simulate.py`.

The derived flow records two moments of each class's holds, and not the distribution. The moments
are the notional-weighted mean hold and the notional-weighted mean square root of the hold. `T` cannot
be integrated exactly from them, so two tables stand in for it:

- `bound` holds the least `T(v)` over every distribution of holds that has both moments. The holds lie
  on a grid within the class's range. The search is a linear programme with three equality
  constraints, so an optimum sits on at most three holds. Enumerating every three-hold support on
  the grid finds it. The table is a lower bound on the class's fee for holds on the grid. A lower
  bound is the conservative side for house income.
- `central` holds the estimate for the distribution that is closest in relative entropy to the
  measured within-hour holding profile and that has both moments. The profile is in
  `papertrade_holding.csv`, with holds log-uniform inside each bucket. The table is an estimate and
  not a bound.

This module does not run the simulation. `model/simulate.py` builds the tables here for each churn
class and applies them.
"""

import math
from itertools import combinations

import numpy as np

HOUR_S = 3600.0
# The number of holds on the bound's grid, which are log-spaced from `GRID_LOW_S` to an hour.
GRID_POINTS = 160
GRID_LOW_S = 0.01
# The number of holds for each profile bucket in `central`.
PROFILE_POINTS = 40
# The profile's first bucket starts at zero, but its holds start at this many seconds.
# `research/spread-calibration/calib/fee.py` takes them in the same way.
PROFILE_LOW_S = 0.5
# The points of the tables' argument `v = 2 s / sigma`, in square-root-hour units. The first point is
# zero, and the others are log-spaced. A fill's spread is 0.1 to 12 bps. An open hour's `sigma` is
# 2 to 500 bps. So `v` is 4e-4 to 12 in any market that the study prices. A lookup interpolates
# linearly in `v` between zero and the first log-spaced point, and linearly in the logarithm of `v`
# above it.
V = np.concatenate([[0.0], np.exp(np.linspace(np.log(1e-5), np.log(1e2), 600))])
# The number of values of `v` that the bound's minimum handles at a time, which limits memory use.
V_CHUNK = 50

_erf = np.vectorize(math.erf, otypes=[float])


def psi(u):
    """Returns `E[max(Z - u, 0)]` for a standard normal `Z`."""
    u = np.asarray(u, dtype=float)
    pdf = np.exp(-0.5 * u * u) / math.sqrt(2 * math.pi)
    tail = 0.5 * (1.0 - _erf(u / math.sqrt(2.0)))
    return pdf - u * tail


def weights(fee, hold_s: np.ndarray, v: np.ndarray = V) -> np.ndarray:
    """Returns `fee(h) * sqrt(h) * psi(v / sqrt(h))` for each `v` in the rows and each hold in the columns, with `h` in hours.

    The weight is zero for a hold of zero.
    """
    h = np.asarray(hold_s, dtype=float) / HOUR_S
    root = np.sqrt(h)
    share = fee.bps(hold_s) / 1e4
    v = np.asarray(v, dtype=float)[:, None]
    with np.errstate(divide="ignore", invalid="ignore"):
        w = share * root * psi(np.where(root > 0, v / np.where(root > 0, root, 1.0), np.inf))
    return np.where(root > 0, w, 0.0)


def hold_grid(min_hold_s: float = 0.0, max_hold_s: float = HOUR_S, points: int = GRID_POINTS) -> np.ndarray:
    """Returns the bound's holds in seconds, as a log-spaced grid from `min_hold_s` up to `max_hold_s`.

    When `min_hold_s` is zero, the grid starts at `GRID_LOW_S` and has a hold of zero in front of it. When
    `min_hold_s` is positive, the grid starts at the larger of `min_hold_s` and `GRID_LOW_S`, and has no zero hold.
    """
    lo = max(min_hold_s, GRID_LOW_S)
    grid = np.exp(np.linspace(np.log(lo), np.log(max_hold_s), points))
    return grid if min_hold_s > 0 else np.concatenate([[0.0], grid])


def bound_supports(hold_s: np.ndarray, mean_hold_h: float, mean_sqrt_hold_h: float) -> tuple[np.ndarray, np.ndarray]:
    """Returns every distribution on at most three of `hold_s` with total 1, mean hold `mean_hold_h` and mean square-root hold `mean_sqrt_hold_h`.

    These are the basic feasible solutions of the linear programme. The result is a pair of the index
    triples and their probabilities. Raises `ValueError` when no distribution on the grid has both moments.
    """
    h = np.asarray(hold_s, dtype=float) / HOUR_S
    r = np.sqrt(h)
    idx = np.array(list(combinations(range(len(h)), 3)), dtype=np.int64)
    a = np.stack([np.ones(idx.shape), h[idx], r[idx]], axis=1)  # (triples, 3 rows, 3 columns)
    b = np.array([1.0, mean_hold_h, mean_sqrt_hold_h])
    det = np.linalg.det(a)
    ok = np.abs(det) > 1e-14
    p = np.full(idx.shape, -1.0)
    p[ok] = np.linalg.solve(a[ok], np.broadcast_to(b, (ok.sum(), 3))[..., None])[..., 0]
    feasible = ok & (p >= -1e-12).all(axis=1)
    if not feasible.any():
        raise ValueError(f"no distribution on the grid has mean {mean_hold_h} h and mean root {mean_sqrt_hold_h}")
    return idx[feasible], np.clip(p[feasible], 0.0, None)


def single_hold(mean_hold_h: float, mean_sqrt_hold_h: float) -> bool:
    """Returns whether the moments allow one distribution only, with every hold at the mean.

    That happens when the square of the mean square root reaches the mean. This is Jensen's bound.
    """
    return mean_sqrt_hold_h**2 >= mean_hold_h * (1 - 1e-9)


def bound_table(fee, mean_hold_h: float, mean_sqrt_hold_h: float, min_hold_s: float = 0.0) -> np.ndarray:
    """Returns the least `T(v)` at each point of `V` over the distributions that `bound_supports` finds."""
    if single_hold(mean_hold_h, mean_sqrt_hold_h):
        return weights(fee, np.array([mean_hold_h * HOUR_S]))[:, 0]
    grid = hold_grid(min_hold_s)
    idx, p = bound_supports(grid, mean_hold_h, mean_sqrt_hold_h)
    w = weights(fee, grid)  # (v, holds)
    return np.concatenate([np.min((w[i : i + V_CHUNK, idx] * p[None]).sum(axis=2), axis=1) for i in range(0, len(V), V_CHUNK)])


def profile_holds(holding: tuple, min_hold_s: float = 0.0) -> tuple[np.ndarray, np.ndarray]:
    """Returns the within-hour holding profile as holds in seconds and their notional shares.

    Each bucket is log-uniform. A bucket's holds start no earlier than `PROFILE_LOW_S` and `min_hold_s`, and
    end no later than an hour. A bucket that is cut only in part keeps its whole share, and a bucket that
    is cut away entirely is left out. The shares are then normalised to sum to 1.
    """
    holds, mass = [], []
    for lo, hi, share in holding:
        lo, hi = max(lo, PROFILE_LOW_S, min_hold_s), min(hi, HOUR_S)
        if hi <= lo or share <= 0:
            continue
        edges = np.exp(np.linspace(np.log(lo), np.log(hi), PROFILE_POINTS + 1))
        holds.append(np.sqrt(edges[:-1] * edges[1:]))
        mass.append(np.full(PROFILE_POINTS, share / PROFILE_POINTS))
    holds, mass = np.concatenate(holds), np.concatenate(mass)
    return holds, mass / mass.sum()


def tilt(holds_s: np.ndarray, prior: np.ndarray, mean_hold_h: float, mean_sqrt_hold_h: float) -> np.ndarray:
    """Returns the distribution on `holds_s` that is closest to `prior` in relative entropy and has both moments.

    It is `prior * exp(a h + b sqrt(h))`, normalised. The function finds `(a, b)` by Newton's method on the
    convex dual, with a backtracking line search. Raises `ValueError` when 200 iterations do not converge.
    """
    x = np.stack([holds_s / HOUR_S / mean_hold_h, np.sqrt(holds_s / HOUR_S) / mean_sqrt_hold_h], axis=1)
    target = np.ones(2)
    theta = np.zeros(2)

    def dual(th):
        z = x @ th
        top = z.max()
        return top + np.log((prior * np.exp(z - top)).sum()) - th @ target

    for _ in range(200):
        z = x @ theta
        q = prior * np.exp(z - z.max())
        q /= q.sum()
        mean = q @ x
        grad = mean - target
        if np.abs(grad).max() < 1e-8:
            return q
        cov = (x - mean).T @ ((x - mean) * q[:, None])
        step = np.linalg.solve(cov + 1e-12 * np.eye(2), grad)
        size, now = 1.0, dual(theta)
        while dual(theta - size * step) > now - 1e-4 * size * grad @ step and size > 1e-8:
            size /= 2
        theta = theta - size * step
    raise ValueError(f"no tilt of the profile has mean {mean_hold_h} h and mean root {mean_sqrt_hold_h}")


def central_table(fee, holding: tuple, mean_hold_h: float, mean_sqrt_hold_h: float, min_hold_s: float = 0.0) -> np.ndarray:
    """Returns `T(v)` at each point of `V` under the holding profile tilted to the class's moments."""
    if single_hold(mean_hold_h, mean_sqrt_hold_h):
        return weights(fee, np.array([mean_hold_h * HOUR_S]))[:, 0]
    holds, prior = profile_holds(holding, min_hold_s)
    q = tilt(holds, prior, mean_hold_h, mean_sqrt_hold_h)
    return weights(fee, holds) @ q


def unit_fee(table: np.ndarray, sigma, two_spread):
    """Returns the expected fee per unit of notional, `sigma * T(2 s / sigma)`.

    `sigma` is an array of the hour's standard deviations, and `two_spread` is an array of the spreads of
    both fills. The fee is zero in an hour with no variation, and for a `v` past the last point of `V`.
    """
    sigma = np.asarray(sigma, dtype=float)
    live = sigma > 0
    v = np.where(live, np.asarray(two_spread, dtype=float) / np.where(live, sigma, 1.0), 1.0)
    near = table[0] + (table[1] - table[0]) * v / V[1]  # Linear from v = 0 to the first log-spaced point.
    far = np.interp(np.log(np.maximum(v, V[1])), np.log(V[1:]), table[1:], right=0.0)
    return np.where(live, sigma * np.where(v < V[1], near, far), 0.0)

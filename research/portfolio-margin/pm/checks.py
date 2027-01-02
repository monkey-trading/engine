"""This module builds the test books of the stages and measures how often a book loses more than its equity.

The moves that a book is tested against are sampled jointly, as the callers do it. Each sample is the return
vector of the members in one hour in which every member was open, scaled by the horizon's ratio to the hour.
Every sample also appears with its signs reversed, so that a long and a short book fare alike. Quantiles of
each market alone do not give a portfolio's quantile. Joint sampling keeps the members' joint distribution,
including its tails, as the hourly data has it.

This module does not sample the moves, which `coverage` and `extra` do.
"""

import numpy as np


def pair_book(members, beta, a: str, b: str, size: float, hedge: float) -> np.ndarray:
    """Returns a book with a long position of `size` in `a` and a short position in `b` that offsets `hedge` of
    the loading-weighted exposure of `a`.

    A `hedge` of 0 leaves `b` empty. Sizes are USD notionals, one entry for each member.
    """
    n = np.zeros(len(members))
    n[members.index(a)] = size
    n[members.index(b)] = -hedge * beta[a] * size / beta[b]
    return n


def basket_book(members, beta, rng, size: float, hedge: float) -> np.ndarray:
    """Returns a random long and short basket of the members.

    The short side's loading is `hedge` times the long side's, so the net loading is `1 - hedge` of the long
    side's.

    The largest position has a notional of `size`. If either side has no loading, the function returns the
    random weights times `size`, unscaled.
    """
    k = len(members)
    w = rng.lognormal(0, 0.5, k)
    sign = np.where(np.arange(k) % 2 == 0, 1.0, -1.0)[rng.permutation(k)]
    n = sign * w
    b = np.array([beta[m] for m in members])
    long_load, short_load = (b * np.maximum(n, 0)).sum(), -(b * np.minimum(n, 0)).sum()
    if long_load == 0 or short_load == 0:
        return n * size
    n = np.where(n < 0, n * (hedge * long_load / short_load), n)
    return n * size / np.abs(n).max()


def tail_excess(x: np.ndarray, n: np.ndarray, equity: float, cost: float) -> tuple[float, float]:
    """Returns the share of samples in which the book's loss exceeds `equity`, and the mean excess of the loss.

    `x` holds the sampled moves, one row for each hour, and `n` the book. The loss of a sample is the book's
    loss on that move plus the closing cost `cost`. The mean excess is taken over all samples.
    """
    loss = -(x @ n) + cost
    ex = np.maximum(loss - equity, 0.0)
    return float((ex > 0).mean()), float(ex.mean())

"""This module holds the small statistics that several stages share."""

import numpy as np


def wquantile(x: np.ndarray, w: np.ndarray, q: float) -> float:
    """Returns the weighted empirical quantile.

    This is the smallest value whose cumulative weight reaches the share `q` of the total weight.
    """
    order = np.argsort(x)
    x, w = x[order], w[order]
    c = np.cumsum(w)
    return float(x[min(np.searchsorted(c, q * c[-1]), len(x) - 1)])


def quantile(x: np.ndarray, q: float) -> float:
    """Returns the empirical quantile, interpolated linearly between order statistics."""
    return float(np.quantile(x, q))


def winsor(x: np.ndarray, p: float = 0.01) -> np.ndarray:
    """Returns `x` with each column clipped at its `p` and `1 - p` quantiles."""
    lo, hi = np.quantile(x, [p, 1 - p], axis=0)
    return np.clip(x, lo, hi)


def corr(a: np.ndarray, b: np.ndarray) -> float:
    """Returns the correlation of `a` and `b`.

    The result is NaN if there are fewer than 3 observations or either series is constant.
    """
    if len(a) < 3 or a.std() == 0 or b.std() == 0:
        return float("nan")
    return float(np.corrcoef(a, b)[0, 1])


def coexceed(a: np.ndarray, b: np.ndarray, p: float = 0.05) -> float:
    """Returns the chance that `b` is beyond its own `p` tail, given that `a` is beyond its `p` tail on the same side.

    The result is the average over the two sides. It equals `p` when the series are independent. It is NaN
    when no observation of `a` is in a tail, which can happen only with NaN input.
    """
    out = []
    for sign in (1, -1):
        x, y = sign * a, sign * b
        hit = x >= np.quantile(x, 1 - p)
        if hit.sum() == 0:
            return float("nan")
        out.append(float((y[hit] >= np.quantile(y, 1 - p)).mean()))
    return float(np.mean(out))

"""This module computes a loss reading over a trailing window, and the stress level that the reading drives.

The reading at a bin is the loss summed over the trailing `w` bins, including that bin.

The level follows `crates/core/src/stress.rs`. It rises at once when the reading meets the threshold. It steps down
only once the cooldown has passed since it rose, and the reading is below the threshold again.

This module does not generate losses. `trigger/honest.py` and `trigger/pairs.py` do that."""

import numpy as np

COOLDOWN_S = 300.0  # The cooldown in seconds. It is the value of `stress_cooldown_ms` at genesis.


def trailing(series: np.ndarray, w: int) -> np.ndarray:
    """Returns the sum of `series` over each bin's trailing `w` bins. The first bins sum fewer than `w` bins."""
    c = np.concatenate([[0.0], np.cumsum(series, dtype=np.float64)])
    idx = np.arange(1, len(series) + 1)
    return c[idx] - c[np.maximum(idx - w, 0)]


def hourly_max(reading: np.ndarray, bins_per_hour: int) -> np.ndarray:
    """Returns the highest reading within each whole hour. The bins after the last whole hour are ignored."""
    hours = len(reading) // bins_per_hour
    return reading[: hours * bins_per_hour].reshape(hours, bins_per_hour).max(axis=1)


def raised(reading: np.ndarray, threshold: float, cooldown_bins: int) -> np.ndarray:
    """Returns whether the level is raised at each bin.

    The level is raised from the first bin at which the reading meets `threshold`. It stays raised until the first bin,
    at least `cooldown_bins` later, at which the reading no longer meets the threshold."""
    n = len(reading)
    above = reading >= threshold
    idx = np.arange(n)
    next_above = np.minimum.accumulate(np.where(above, idx, n)[::-1])[::-1]
    next_below = np.minimum.accumulate(np.where(~above, idx, n)[::-1])[::-1]
    out = np.zeros(n, dtype=bool)
    pos = 0
    while pos < n:
        a = int(next_above[pos])
        if a >= n:
            break
        b = n if a + cooldown_bins >= n else int(next_below[a + cooldown_bins])
        out[a:b] = True
        pos = b
    return out


def disjoint_room(honest: np.ndarray, w: int, threshold: float) -> np.ndarray:
    """Returns, for each disjoint window of `w` bins, the most that an attacker adds before the reading meets `threshold`.

    The value is `max(0, threshold - honest loss in the window)`. Summed over the windows of a day, it is an upper limit
    of the attacker's loss for the day. The reading must stay under the threshold over these windows, as over any other
    window. The limit does not include the overshoot of the command that crosses the threshold."""
    k = len(honest) // w
    per = honest[: k * w].reshape(k, w).sum(axis=1)
    return np.maximum(threshold - per, 0.0)


def strata(vol: np.ndarray, is_open: np.ndarray, uppers=(0.50, 0.80, 0.95, 0.99, 1.00)) -> np.ndarray:
    """Returns each hour's volatility stratum, which is its rank among the open hours, or -1 for a closed hour.

    The strata use the shares of `derive/sample.py` in `research/rogue-operator`. They are the quietest half of the
    hours, then 50% to 80%, 80% to 95%, 95% to 99%, and the most volatile 1%. `vol` holds each hour's volatility."""
    out = np.full(len(vol), -1, dtype=np.int64)
    open_idx = np.flatnonzero(is_open)
    order = open_idx[np.argsort(vol[open_idx], kind="stable")]
    lo = 0
    for k, upper in enumerate(uppers):
        hi = int(round(upper * len(order)))
        out[order[lo:hi]] = k
        lo = hi
    return out

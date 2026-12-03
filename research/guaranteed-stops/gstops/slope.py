"""The sloped premium: premium(d) = base + slope x (d - dmin), and the maximum distance it allows.

The fixed premium at the minimum distance undercharges wider stops, so the proposal lets the premium
rise with the distance, in the proposed engine form (tenths of a basis point, slope in milli):

    premium_tenth(d) = base_tenth + ceil(slope_milli x (d - dmin) / 1000)

For a candidate maximum distance D the slope is the least one at which every priced grid distance in
(dmin, D] has premium x (1 + TOLERANCE) at or above its loaded cost per trigger. The maximum distance is
the widest D whose sloped premium is within a third of D and within the engine's 1,000 bps ceiling, and
no wider than the last distance priced without a gap from the minimum distance.
"""

import math

import numpy as np

from gstops.premium import SHARE_OF_DISTANCE, TOLERANCE

MIN_SLOPE_BPS = 0.0001      # floor on the slope, bps of premium per bp of distance
PREMIUM_CEILING_BPS = 1000  # the engine's ceiling on a premium, 10% of notional
MILLI = 10_000              # slope_milli per (bp of premium per bp of distance)


def round_up_tenth(x: float) -> float:
    return math.ceil(x * 10 - 1e-9) / 10


def milli_up(slope_bps: float) -> int:
    """The slope in `premium_slope_milli`, rounded up, at least 1."""
    return max(1, math.ceil(slope_bps * MILLI - 1e-9))


def premium_tenth(base_bps: float, slope_milli: int, d: float, d_min: float) -> int:
    """The proposed engine form of the premium at distance `d` in tenths of a bp."""
    return round(base_bps * 10) + math.ceil(slope_milli * (d - d_min) / 1000 - 1e-9)


def fit_slope(grid, loaded, at: int, top: int, base_bps: float, tolerance: float = TOLERANCE) -> int:
    """`slope_milli`, the least that covers every priced distance in (grid[at], grid[top]]."""
    need = MIN_SLOPE_BPS
    for i in range(at + 1, top + 1):
        if np.isfinite(loaded[i]):
            need = max(need, (loaded[i] / (1 + tolerance) - base_bps) / (grid[i] - grid[at]))
    return milli_up(need)


def fit(grid, loaded, at: int, base_bps: float, share: float = SHARE_OF_DISTANCE,
        ceiling: float = PREMIUM_CEILING_BPS, tolerance: float = TOLERANCE) -> dict:
    """The slope and maximum distance for one market; `grid` in bps, `loaded` the cost per trigger in bps,
    `at` the index of the minimum distance. The widest qualifying D within the contiguous priced run."""
    d_min = grid[at]
    best = {"slope_milli": 1, "top": at, "premium_tenth": premium_tenth(base_bps, 1, d_min, d_min)}
    for top in range(at + 1, len(grid)):
        if not np.isfinite(loaded[top]):
            break
        s = fit_slope(grid, loaded, at, top, base_bps, tolerance)
        p = premium_tenth(base_bps, s, grid[top], d_min)
        if p / 10 <= share * grid[top] + 1e-9 and p / 10 <= ceiling:
            best = {"slope_milli": s, "top": top, "premium_tenth": p}
    return best

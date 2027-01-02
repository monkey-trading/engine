"""Fits the sloped premium `premium(d) = base + slope x (d - dmin)`, and the maximum distance that it allows.

A fixed premium at the minimum distance undercharges wider stops. The proposal therefore lets the premium rise
with the distance. It uses the form that the engine would take. The premium is in tenths of a basis point and the slope is in
milli:

    premium_tenth(d) = base_tenth + ceil(slope_milli x (d - dmin) / 1000)

Here `d` and `dmin` are in bps. Take a candidate maximum distance `D`. The slope is the smallest one, and at least
1 milli, at which every priced grid distance above `dmin` and up to `D` meets one condition. The premium times
`(1 + TOLERANCE)` must be at least the loaded cost per trigger.

The maximum distance is the widest `D` that meets three conditions. The sloped premium at `D` is within a third
of `D`. It is also within the engine's ceiling of 1,000 bps. Finally, `D` is no wider than the last distance that
the data prices without a gap after the minimum distance.

This module does not compute the loaded costs. `stages.loaded_curves` does, and `stages.slope_rows` reads them from
`premium_curves.csv`. `stages.stage_slope` writes the results.
"""

import math

import numpy as np

from gstops.premium import SHARE_OF_DISTANCE, TOLERANCE

MIN_SLOPE_BPS = 0.0001      # The smallest slope that `fit_slope` returns before rounding, in bps of premium for each bp of distance.
PREMIUM_CEILING_BPS = 1000  # The engine's ceiling on a premium, which is 10% of the notional.
MILLI = 10_000              # The value of `slope_milli` for a slope of one bp of premium for each bp of distance.


def round_up_tenth(x: float) -> float:
    """Returns `x` rounded up to a multiple of 0.1, ignoring an excess of up to 1e-9 tenths."""
    return math.ceil(x * 10 - 1e-9) / 10


def milli_up(slope_bps: float) -> int:
    """Returns the slope `slope_bps` in the unit of `premium_slope_milli`, rounded up, and at least 1."""
    return max(1, math.ceil(slope_bps * MILLI - 1e-9))


def premium_tenth(base_bps: float, slope_milli: int, d: float, d_min: float) -> int:
    """Returns the premium at distance `d` in tenths of a bp, in the engine form that the proposal uses.

    The base premium `base_bps` is in bps, and the function rounds it to a whole number of tenths. The distances `d` and
    `d_min` are in bps.
    """
    return round(base_bps * 10) + math.ceil(slope_milli * (d - d_min) / 1000 - 1e-9)


def fit_slope(grid, loaded, at: int, top: int, base_bps: float, tolerance: float = TOLERANCE) -> int:
    """Returns the smallest `slope_milli` that covers every priced distance above `grid[at]` up to `grid[top]`.

    A distance is covered when the premium times `(1 + tolerance)` is at least the loaded cost `loaded` there.
    A distance that the data does not price is skipped.
    """
    need = MIN_SLOPE_BPS
    for i in range(at + 1, top + 1):
        if np.isfinite(loaded[i]):
            need = max(need, (loaded[i] / (1 + tolerance) - base_bps) / (grid[i] - grid[at]))
    return milli_up(need)


def fit(grid, loaded, at: int, base_bps: float, share: float = SHARE_OF_DISTANCE,
        ceiling: float = PREMIUM_CEILING_BPS, tolerance: float = TOLERANCE) -> dict:
    """Returns the slope, the maximum distance and the premium at it, for one market.

    The argument `grid` holds the distances in bps, and `loaded` holds the loaded cost per trigger in bps at each
    distance. The index `at` is that of the minimum distance. The maximum distance is the widest `D` whose
    premium is within `share` of `D` and within `ceiling`. The search stops at the first distance that the data
    does not price. When no wider distance qualifies, the result has the minimum distance as its top and a
    slope of 1. The keys of the result are `slope_milli`, `top`, which is an index into `grid`, and
    `premium_tenth`, which is in tenths of a bp.
    """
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

"""Computes the premium per trigger, its loading and the minimum distance of a guaranteed stop.

The module also measures what a premium that is fixed at its minimum-distance value does at other distances.

The design charges a premium only if the stop triggers. The premium is a base amount for each market at the
minimum distance, and `slope.py` raises it as the distance grows. The expected premium income of a stop is
`P x (chance of a trigger)`. The expected cost of a stop has two parts. The first part is the chance of a trigger
times the shortfall past the stop's level, given a trigger. The second part is the closing spread that the house
forgoes, because the stop fills exactly at its level. The chance of a trigger appears in both, so it cancels.
The premium that covers the cost is therefore

    P(market, d) = E[shortfall | trigger, d] + closing spread

for any holding time of a position. The trigger probability for each day held only sizes the income and the
cost.

Two entry patterns set the cost. A trader who opens a stop at a random time meets the market's ordinary gaps and
jumps. The study calls this pattern `average`. It uses every open step and holds each stop for up to five days.
A trader who times the stop to a closure meets the next gap and nothing else. A guaranteed stop invites this
choice. The study calls this pattern `gap`. It uses the last open step before each closure and holds each stop
until the reopening.

The data does not say which traders follow which pattern. The premium is therefore the trigger-weighted mean
cost of a book in which a stated share of the stops is gap-timed (`mixture`). The table of several such shares
shows what each share would charge. The earnings releases of the shares are reported beside it.

The premium is loaded for tail error in two steps. First, `stops.py` gives `boot90_bps`, which is the 90th
percentile of `E[shortfall | trigger]` over 400 resamples of the weeks. The bootstrap prices the sampling error of
the sample's gaps. `premium_curve` reads that value. Second, the shortfall part of each curve that the hourly window supplies is also multiplied by the tail ratio of the long
daily history (`gaps.tail_ratio`, never below 1). `stages.loaded_curves` applies the ratio, because the window
covers a market for only two years. The ratio prices the chance that the sample's years are quieter or noisier
than the long history. The pooled gap-timed and earnings curves of the shares come from the daily history from
2016, so `stages.loaded_curves` does not multiply them.

This module does not simulate stops or fit the slope. `sim.py` and `stops.py` simulate stops, and `slope.py`
fits the slope.
"""

import numpy as np

from gstops import sim

SHARE_OF_DISTANCE = 1 / 3  # The largest premium that a stop at the minimum distance may cost, as a share of the distance.
TOLERANCE = 0.25          # The share by which the cost of a wider stop may exceed the premium, for the premium to cover it.
GRID = sim.DISTANCES      # The distances that the study prices, as fractions of the entry price.


def index_rows(rows: list[dict]) -> dict:
    """Returns `rows` of `stops.csv` indexed by symbol, source and mode, then by side, then by distance."""
    out: dict = {}
    for r in rows:
        out.setdefault((r["symbol"], r["source"], r["mode"]), {}).setdefault(r["side"], {})[r["distance"]] = r
    return out


def premium_curve(by_side: dict, spread_bps: float, key: str = "boot90_bps") -> np.ndarray:
    """Returns the premium `P(d)` in bps at each distance of `GRID`, from the two sides of one mode.

    The premium uses the dearer side plus the closing spread `spread_bps`. It is NaN at a distance where neither
    side has enough triggers to estimate.
    """
    out = np.full(len(GRID), np.nan)
    for i, d in enumerate(GRID):
        vals = [s[d][key] for s in by_side.values() if d in s and np.isfinite(s[d][key])]
        if vals:
            out[i] = max(vals) + spread_bps
    return out


def trigger_curve(by_side: dict) -> np.ndarray:
    """Returns the chance that a stop triggers within its hold, at each distance of `GRID`.

    The chance is the one of the side on which a trigger is likelier. It is 0 at a distance with no data.
    """
    out = np.zeros(len(GRID))
    for i, d in enumerate(GRID):
        out[i] = max([s[d]["trigger_share"] for s in by_side.values() if d in s] or [0.0])
    return out


def mixture(cost_a, p_a, cost_g, p_g, selection: float) -> np.ndarray:
    """Returns the premium per trigger for a book in which the share `selection` of the stops is timed to a gap.

    The other stops are opened at random. The premium is the trigger-weighted mean cost. Income is `P x` the
    number of triggers, and cost is the sum of `p x cost`.

    The gap-timed cost never falls as the distance grows. A priced gap-timed cost is raised to the last priced
    cost before it, when that is higher. A gap-timed cost that is unpriced takes the last priced cost and the
    last priced chance. A gap-timed cost before the first priced one stays unpriced and has no weight. A distance
    beyond the data is therefore not cheaper for gap-timed stops. The result is NaN where the random-entry cost is
    unpriced.
    """
    cost_g, p_g = np.array(cost_g, dtype=float), np.array(p_g, dtype=float)
    last = None
    for i in range(len(GRID)):
        if np.isfinite(cost_g[i]):
            cost_g[i] = max(cost_g[i], cost_g[last]) if last is not None else cost_g[i]
            last = i
        elif last is not None:
            cost_g[i], p_g[i] = cost_g[last], p_g[last]
    weight_g = np.where(np.isfinite(cost_g), selection * p_g, 0.0)
    weight_a = (1 - selection) * np.asarray(p_a)
    with np.errstate(invalid="ignore", divide="ignore"):
        return np.where(np.isfinite(cost_a), (weight_a * cost_a + weight_g * np.where(np.isfinite(cost_g), cost_g, 0.0)) / (weight_a + weight_g), np.nan)


def minimum_distance(curve_bps: np.ndarray, share: float = SHARE_OF_DISTANCE, floor: float = 0.0) -> int | None:
    """Returns the index of the smallest distance that is at least `floor` and whose premium is at most `share` times the distance.

    Returns `None` when no distance that the data prices meets both conditions. The argument `floor` is a
    fraction of the entry price.
    """
    for i in range(len(GRID)):
        if np.isfinite(curve_bps[i]) and GRID[i] >= floor - 1e-12 and curve_bps[i] / 1e4 <= share * GRID[i]:
            return i
    return None


def maximum_distance(curve_bps: np.ndarray, at: int, tolerance: float = TOLERANCE) -> int:
    """Returns the index of the widest distance that the premium at index `at` covers.

    The search starts after `at` and stops at the first distance that the data does not price. It also stops at the first
    distance whose cost is more than the fraction `tolerance` above the premium at `at`.
    """
    last = at
    for i in range(at + 1, len(GRID)):
        if not np.isfinite(curve_bps[i]) or curve_bps[i] > curve_bps[at] * (1 + tolerance):
            break
        last = i
    return last


def over_charge(curve_bps: np.ndarray, at: int) -> np.ndarray:
    """Returns the premium at index `at` divided by the premium that each distance needs, minus one.

    The result is positive where the fixed premium charges more than the cost, and negative where it charges
    less. It is NaN where a distance is unpriced.
    """
    with np.errstate(invalid="ignore", divide="ignore"):
        return curve_bps[at] / curve_bps - 1.0

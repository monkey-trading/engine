"""The premium per trigger, its loading, the minimum distance, and what a premium held at its
minimum-distance value does at other distances.

The design charges a premium only if the stop triggers: a base per market at the minimum distance,
which `slope.py` raises with the distance. Expected premium income per stop is then
`P x (chance of a trigger)`, and expected cost is the chance of a trigger times the
shortfall past the level given a trigger, plus the closing spread the house forgoes because the stop
fills exactly at its level. The chance of a trigger cancels, so the premium that covers the cost is

    P(market, d) = E[shortfall | trigger, d] + closing spread

whatever a position's hold, and `trigger probability per day held` only sizes the income and the cost.

Two entry patterns set it. A trader who opens a stop at random times meets the market's ordinary gaps
and jumps (`average`: every open step, held up to five days). A trader who times the stop to a closure,
the choice a guaranteed stop invites, meets the next gap and nothing else (`gap`: the last open step
before each closure, held to the reopening). Which traders do which is not in the data, so the premium
is the trigger-weighted mean cost of a book in which a stated share of the stops is gap-timed (`mixture`),
and the table of that share shows what each would charge. The shares' earnings releases are reported beside it.

Loading, for tail error: the 90th percentile of E[shortfall | trigger] over 400 resamples of the weeks,
times the long daily history's tail ratio (`gaps.tail_ratio`, never below 1) for a market the hourly
window covers for two years only. The bootstrap prices the sampling error of the sample's gaps; the
ratio prices the sample's years being quieter or noisier than the long history.
"""

import numpy as np

from gstops import sim

SHARE_OF_DISTANCE = 1 / 3  # the largest premium a stop at the minimum distance may cost, as a share of the distance
TOLERANCE = 0.25          # how far above the premium the cost of a wider stop may be
GRID = sim.DISTANCES


def index_rows(rows: list[dict]) -> dict:
    out: dict = {}
    for r in rows:
        out.setdefault((r["symbol"], r["source"], r["mode"]), {}).setdefault(r["side"], {})[r["distance"]] = r
    return out


def premium_curve(by_side: dict, spread_bps: float, key: str = "boot90_bps") -> np.ndarray:
    """P(d) over `GRID` in bps from a mode's two sides: the dearer side, NaN where neither side has enough triggers."""
    out = np.full(len(GRID), np.nan)
    for i, d in enumerate(GRID):
        vals = [s[d][key] for s in by_side.values() if d in s and np.isfinite(s[d][key])]
        if vals:
            out[i] = max(vals) + spread_bps
    return out


def trigger_curve(by_side: dict) -> np.ndarray:
    """The chance a stop triggers within its hold, over `GRID`, on the side it is likelier to."""
    out = np.zeros(len(GRID))
    for i, d in enumerate(GRID):
        out[i] = max([s[d]["trigger_share"] for s in by_side.values() if d in s] or [0.0])
    return out


def mixture(cost_a, p_a, cost_g, p_g, selection: float) -> np.ndarray:
    """The premium per trigger for a book in which `selection` of the stops are timed to a gap and the
    rest opened at random: the trigger-weighted mean cost, since income is `P x` triggers and cost is
    the sum of `p x cost`. Where the gap-timed cost is unpriced it takes the last priced cost and chance
    (a cost that does not fall with distance), so a distance beyond the data is not cheaper for it."""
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
    """Index of the smallest distance, at or above `floor`, whose premium is within `share` of the
    distance. None when no distance the data prices is."""
    for i in range(len(GRID)):
        if np.isfinite(curve_bps[i]) and GRID[i] >= floor - 1e-12 and curve_bps[i] / 1e4 <= share * GRID[i]:
            return i
    return None


def maximum_distance(curve_bps: np.ndarray, at: int, tolerance: float = TOLERANCE) -> int:
    """Index of the widest distance, before the data stops pricing or the first one costing more than
    `tolerance` over the premium at `at`, that the premium at `at` covers."""
    last = at
    for i in range(at + 1, len(GRID)):
        if not np.isfinite(curve_bps[i]) or curve_bps[i] > curve_bps[at] * (1 + tolerance):
            break
        last = i
    return last


def over_charge(curve_bps: np.ndarray, at: int) -> np.ndarray:
    """Premium at `at` against the premium each distance needs, as a ratio minus one: positive where
    the fixed premium charges more than the cost, negative where it charges less."""
    with np.errstate(invalid="ignore", divide="ignore"):
        return curve_bps[at] / curve_bps - 1.0

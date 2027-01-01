"""This module turns the studies' figures into the options proposal: the smile's bounds, the caps and the spread.

It rounds the figures outward into the values proposed, and it formats them as the genesis file's section.

This module does not run the studies or read their results. `run.py` reads the results of `opts.stage_bounds` and
`opts.stage_house` and passes them to `pick`.
"""

import json
import math

from opts.bounds import round_down, round_up
from opts.common import CURRENCIES, RESULTS

STALENESS_CANDIDATES_MIN = (1, 2, 5, 10, 15, 30, 60)
# The unhedged window, in hours, that the proposed spread covers. The study's table also gives 4 and 24 hours.
SPREAD_HORIZON_H = 1


def bps(points: float) -> int:
    """Returns `points` volatility points, or percent, as basis points of 1.0. For example, 25 points is 2,500 basis
    points."""
    return int(round(points * 100))


def tenth_bps(share: float) -> int:
    """Returns a share of NAV in tenths of a basis point, rounded down. Rounding down makes a cap tighter."""
    return int(math.floor(share * 100_000))


def pick(bounds: dict, house: dict) -> dict:
    """Returns the values to propose for each currency, by rounding the figures of the studies outward.

    The caps are the exception, because `tenth_bps` rounds them down, which makes them tighter.

    The argument `bounds` is the content of `bounds.json`, which `opts.stage_bounds` writes, with `staleness_drift`
    added by `run.py`. The argument `house` is the content of `house.json`, which `opts.stage_house` writes. The
    level floor is rounded down, and the level ceiling, the steps and the spread are rounded up. The ceiling is 1.1
    times the highest level that the study saw. The staleness is the longest candidate, in minutes, whose drift in
    `staleness_drift` is at most the spread, or one minute when none is.
    """
    out = {}
    for cur in CURRENCIES:
        b, h = bounds[cur], house[cur]
        lv = b["level"]
        lo = min(lv["weekly"]["q0"], lv["monthly"]["q0"], lv["dvol_hourly"]["q0"])
        hi = max(lv["weekly"]["q100"], lv["monthly"]["q100"], lv["dvol_hourly"]["q100"])
        half = round_up(h["spread_by_horizon_h"][str(SPREAD_HORIZON_H)]["q99"], 0.5)
        drift = {m: d for m, d in b["staleness_drift"].items()}
        ok = [m for m in STALENESS_CANDIDATES_MIN if drift[str(m)] <= half]
        out[cur] = {
            "level_floor_pts": round_down(lo, 5.0), "level_ceiling_pts": round_up(1.1 * hi, 25.0),
            "step_minute_pts": round_up(b["step_per_minute_weekly_q99.99"], 0.25),
            "step_hour_pts": round_up(b["step_per_hour_weekly_q99.9"], 0.5),
            "staleness_ms": (max(ok) if ok else 1) * 60_000,
            "spread_pts": half,
            "delta_tenth_bps": tenth_bps(h["delta_share"]), "gamma_tenth_bps": tenth_bps(h["gamma_share"]),
            "vega_tenth_bps": tenth_bps(h["vega_share"]),
        }
    return out


def toml(vals: dict) -> str:
    """Returns the proposal in genesis format. The argument `vals` is the result of `pick`."""
    lines = [
        "# Proposed by research/options-calibration (#640) for the owner's decision; not applied. The section",
        "# and its keys are a proposal: the options feature fixes the table the engine reads.",
        "# Volatilities and spreads are in basis points of 1.0 (25 vol points is 2500). A cap is a share of house NAV in",
        "# tenths of a basis point: delta in dollars of the underlying, gamma as the change in that delta for a 1% move, and",
        "# vega in dollars per vol point. Steps are the largest change of a smile's ATM level the house accepts in",
        "# the window; a smile older than staleness_ms is refused.",
        "[genesis.params.options]",
        "settlement_window_ms = 1800000",
        "",
    ]
    for cur, v in vals.items():
        lines += [
            "[[genesis.params.options.underlyings]]",
            f'symbol = "{cur}-USD"',
            f"atm_vol_floor_bps = {bps(v['level_floor_pts'])}",
            f"atm_vol_ceiling_bps = {bps(v['level_ceiling_pts'])}",
            f"max_step_per_minute_bps = {bps(v['step_minute_pts'])}",
            f"max_step_per_hour_bps = {bps(v['step_hour_pts'])}",
            f"staleness_ms = {v['staleness_ms']}",
            f"vol_spread_bps = {bps(v['spread_pts'])}",
            f"net_delta_cap_tenth_bps = {v['delta_tenth_bps']}",
            f"net_gamma_cap_tenth_bps = {v['gamma_tenth_bps']}",
            f"net_vega_cap_tenth_bps = {v['vega_tenth_bps']}",
            "",
        ]
    return "\n".join(lines)

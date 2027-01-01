"""Builds the proposal in genesis format from the results of the earlier stages.

The proposal is the text of `results/proposal.toml`. It holds the `[genesis.params.guaranteed_stops]` table and one
`[[genesis.guaranteed_stops]]` table for each launch market. `HEADER` is the comment block that opens the file.
The module only builds the text. `stages.stage_proposal` writes it. The module does not write `results/report.md`,
which `report.py` writes.
"""

import math

import numpy as np

from gstops import io
from gstops.common import RESULTS, genesis, launch_markets

HEADER = """# PROPOSAL for the owner (#636). Nothing here is decided, and nothing reads it.
#
# Values from research/guaranteed-stops (results/report.md has the method and the limits):
# - premium_bps: charged on the stop's notional only if it triggers; the mean cost per trigger of
#   a book in which a quarter of the stops are timed to the next closure and the rest opened at
#   random, at the minimum distance, plus the closing spread the fill at the level forgoes,
#   loaded for tail error, rounded up to a tenth of a basis point.
# - min_distance_bps: the least distance at which the premium is within a third of the distance (a wider
#   share where none is, see share_used in premium.csv), and at least the market's min_level_distance_bps.
# - premium_slope_milli: the premium rises with the stop's distance d, in tenths of a basis point,
#   premium(d) = premium_bps x 10 + ceil(premium_slope_milli x (d - min_distance_bps) / 1000), with d in bps.
#   It is the least slope at which every priced distance up to max_distance_bps costs the house no more
#   than 125% of the premium there (slope.csv), and at least 1.
# - max_distance_bps: the widest distance at which that sloped premium is within a third of the distance
#   and within 1,000 bps (10% of notional), and no wider than the last distance priced without a gap
#   from the minimum distance.
# - min_distance_multiplier_bps: the minimum distance at stress levels 0, 1 and 2, by asset class.
# - cap_bps and cap_floor: the market's guaranteed-stop notional cap, as the exposure cap's
#   own pair (a share of house NAV, and a dollar floor under it); total_cap_* the same for all
#   markets together. A quarter of level 1's acceptance of an ordinary gap loss (80% of the cap).
"""


def round_up(x: float, step: float) -> float:
    """Returns `x` rounded up to a multiple of `step`.

    A quotient that exceeds a whole number of steps by at most 1e-9 is not rounded up.
    """
    return math.ceil(x / step - 1e-9) * step


def three_figures(x: float) -> int:
    """Returns `x` rounded down to three significant figures, or 0 when `x` is not positive."""
    if x <= 0:
        return 0
    step = 10 ** (int(math.floor(math.log10(x))) - 2)
    return int(math.floor(x / step) * step)


def proposal_toml() -> str:
    """Returns the text of the proposal, read from the result files of the earlier stages.

    A market's premium is rounded up to a tenth of a basis point. Its minimum and maximum distances are rounded to
    the nearest basis point. Its caps are the cap ratios times the
    market's own house cap, and the total cap is the total ratio times the genesis's total house cap. Each cap in
    bps is truncated to a whole number. Each cap
    floor is rounded down to three significant figures. The multiples of the minimum distance at stress levels
    1 and 2 are 1 when the stress stage has no value, or a value that is not finite, for the market's asset class. A
    multiple is written in bps. The value 10000 means 1 times the minimum distance. The multiple at stress level 0
    is always 10000.
    """
    g = genesis()
    prem = {r["symbol"]: r for r in io.read_rows("premium.csv")}
    slope = {r["symbol"]: r for r in io.read_rows("slope.csv")}
    cap = {r["symbol"]: r for r in io.read_rows("caps_market.csv")}
    total = io.read_json("caps_total.json")
    stress = {(r["asset_class"], r["level"]): r["proposed_multiple"] for r in io.read_rows("stress_widening.csv")}
    out = [HEADER, "[genesis.params.guaranteed_stops]"]
    out.append(f"total_cap_bps = {int(total['total_cap_over_house_cap'] * g['params']['house_total_cap_bps'])}")
    out.append(f'total_cap_floor = "{three_figures(total["total_cap_over_house_cap"] * float(g["params"]["house_total_cap_floor"]))}"')
    out.append("")
    for m in launch_markets():
        s = m["symbol"]
        p, c = prem[s], cap[s]
        mult = [10000] + [int(round(stress.get((m["asset_class"], lv), 1.0) * 1e4)) if np.isfinite(stress.get((m["asset_class"], lv), np.nan)) else 10000 for lv in (1, 2)]
        out.append(f"[[genesis.guaranteed_stops]]  # {s}")
        out.append(f'symbol = "{s}"')
        out.append(f'premium_bps = "{round_up(p["premium_bps"], 0.1):.1f}"')
        out.append(f'min_distance_bps = {int(round(p["min_distance_bps"]))}')
        out.append(f'max_distance_bps = {int(round(slope[s]["max_distance_bps"]))}')
        out.append(f'premium_slope_milli = {int(slope[s]["slope_milli"])}')
        out.append(f"min_distance_multiplier_bps = {mult}")
        out.append(f'cap_bps = {int(c["cap_over_house_cap"] * m["house_cap_bps"])}')
        out.append(f'cap_floor = "{three_figures(c["cap_over_house_cap"] * float(m["house_cap_floor"]))}"')
        out.append("")
    return "\n".join(out)

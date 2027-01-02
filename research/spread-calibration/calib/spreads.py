"""Proposes spread tiers for every launch market from the market's own volatility.

A tier's spread is what a fill pays on top of the index. The best tier covers two costs, and it is rounded
up to the whole basis points that the engine stores. The first cost is the mean move over the price-lag
window in a busy hour, which is the market's 90th-percentile open hour. The price lag is bounded at 3 s. The second cost is
the adverse selection of ordinary flow. The move over 3 s dominates. A spread that covers it also covers
the move over an honest node's shorter lead.

Larger size tiers double and quadruple the best tier. The stress levels already apply the same widening.
The size tiers keep the genesis's size limits. A large order's adverse selection grows with its size, and
so does the house's exposure to it. This study has no measurement of how fast they grow.

`NORMS` gives the order of magnitude of published retail CFD minimum spreads for each asset class. The
norms are a check and not a calibration target. Brokers publish typical spreads for small tickets on their
own pages, change them often, and widen them for large sizes and in fast markets.

This module does not measure the moves. `calib/volatility.py` computes them. It scales them from hourly bars for every
market, and it also measures them from the sampled hours for the crypto markets. `run.py` passes them to
`calibrate`.
"""

import json
import math

from calib.common import STUDIES, genesis_markets

LAG_S = 3.0
QUANTILE = 90
TIER_MULTIPLIERS = (1, 2, 4)
# The key of the cap calibration's summary that gives ordinary flow's edge against the house. The value is
# the flow's directional raw profit over notional, in basis points.
ADVERSE_KEY = "raw_pnl_over_notional_bps_directional"

# The (low, high) range in basis points of the published minimum spreads, by asset class and for the few
# markets that have their own conventions.
NORMS = {
    "crypto": (4.0, 50.0),
    "fx": (0.5, 1.5),
    "index": (0.4, 1.5),
    "JP225": (1.0, 3.0),
    "XAU-USD": (1.0, 3.0),
    "XAG-USD": (3.0, 10.0),
    "WTI": (3.0, 6.0),
    "BRENT": (3.0, 6.0),
    "equity": (2.0, 10.0),
}


def adverse_bps() -> float:
    """Returns ordinary flow's edge against the house in basis points, from the cap calibration's summary."""
    summary = json.loads((STUDIES["cap"] / "data" / "derived" / "papertrade_summary.json").read_text())
    return float(summary[ADVERSE_KEY])


def norm_for(market: dict) -> tuple[float, float]:
    """Returns the (low, high) range of published minimum spreads for `market` in basis points.

    A range listed for the market's symbol takes precedence over one for its asset class. A market with neither
    uses the range of `equity`.
    """
    return NORMS.get(market["symbol"]) or NORMS.get(market["asset_class"]) or NORMS["equity"]


def best_tier_bps(move_bps: float, adverse: float) -> int:
    """Returns the whole number of basis points that covers the lag move and ordinary flow's edge, at least 1."""
    return max(1, math.ceil(move_bps + adverse - 1e-9))


def best_tier_tenths(move_bps: float, adverse: float) -> float:
    """Returns the spread in basis points, as a multiple of 0.1, that covers the lag move and ordinary flow's edge.

    The result is at least 0.1. A tenth of a basis point is the unit and the floor of FX and index spreads.
    """
    return max(1, math.ceil((move_bps + adverse) * 10 - 1e-9)) / 10


def calibrate(moves: dict) -> list[dict]:
    """Returns one row for each launch market.

    A row holds the move that the best tier covers, the proposed tiers, the genesis tiers, and the result of
    the check against the published norms. `moves` gives each market's statistics of the move over the lag.
    The move is the measured value when the market has one, and otherwise the scaled value.
    """
    adverse = adverse_bps()
    rows = []
    for m in genesis_markets():
        stats = moves["markets"][m["symbol"]]
        measured = stats.get(f"measured_{LAG_S}_p{QUANTILE}")
        move = measured if measured is not None else stats[f"scaled_{LAG_S}_p{QUANTILE}"]
        best = best_tier_bps(move, adverse)
        tiers = [{"up_to": t.get("up_to"), "bps": best * k} for t, k in zip(m["spread_tiers"], TIER_MULTIPLIERS)]
        lo, hi = norm_for(m)
        rows.append({
            "symbol": m["symbol"], "asset_class": m["asset_class"],
            "move_3s_p90_bps": move, "source": "measured" if measured is not None else "scaled",
            "honest_move_0.25s_p90_bps": stats.get(f"measured_0.25_p{QUANTILE}", stats[f"scaled_0.25_p{QUANTILE}"]),
            "adverse_bps": adverse, "tiers": tiers, "genesis_tiers": m["spread_tiers"],
            "norm_low_bps": lo, "norm_high_bps": hi,
            "against_norm": "below" if best < lo else ("above" if best > hi else "within"),
        })
    return rows


def toml_lines(rows: list[dict]) -> str:
    """Returns the proposed `spread_tiers` line for each market, in the form that the genesis carries."""
    out = []
    for r in rows:
        parts = [f'{{ up_to = "{t["up_to"]}", bps = {t["bps"]} }}' if t["up_to"] else f'{{ bps = {t["bps"]} }}' for t in r["tiers"]]
        out.append(f'# {r["symbol"]}\nspread_tiers = [{", ".join(parts)}]')
    return "\n".join(out) + "\n"

"""This module computes what a volume tier costs to earn by trading, and the boost that a holder cannot profit from earning that way.

A holder of notes may want a tier's boost without trading for its own sake. The holder can then earn the tier's counted
volume by wash trading. Wash trading opens opposite positions in two accounts that the holder controls.

Each position is held for at least 60 seconds (`calib.carrot.MIN_HOLD_S`), which is the time a position must be held to
count. Neither position is then a round trip, and a round trip counts nothing. Each account pays the spreads of both its
fills. It also pays the profit fee on the profit of the leg that wins. `calib.carrot.farming_cost_bps` gives this cost in
basis points of the volume that counts.

A tier counts the trailing 30 days. Holding the tier therefore takes its volume once every 30 days.

The boost is farm-proof for a holder of principal `P` when two amounts compare as follows. The extra coupon that the boost
pays on `P` in a year must be at most what holding the tier by farming costs in a year. The spread and the fees that the
farm pays the house then cover the boost that the holder earns.

This module does not simulate the house. `coupon/tranche.py` carries the notes through the house's daily results."""

import csv
import math

from coupon.common import RESEARCH, YEAR_DAYS, use_spread_calibration

WINDOW_DAYS = 30  # The number of trailing UTC days that the volume tiers count.
SECONDS_PER_YEAR = YEAR_DAYS * 86_400  # The number of seconds in a calendar year of `YEAR_DAYS` days.


def market_vol() -> dict[str, float]:
    """Returns each market's annualised volatility, from the cap study's hourly bars (`market_stats.csv`)."""
    path = RESEARCH / "cap-calibration" / "data" / "derived" / "market_stats.csv"
    with path.open() as fh:
        return {r["symbol"]: float(r["vol_ann_window"]) for r in csv.DictReader(fh)}


def sigma_1s_bps(vol_ann: float) -> float:
    """Returns the one-second standard deviation in basis points.

    The annual figure is spread over every second of the calendar year. A market that is open for fewer hours moves more
    in each open second. This reading is therefore the smaller of the two readings, and it is the cheaper one to farm."""
    return vol_ann / math.sqrt(SECONDS_PER_YEAR) * 1e4


def fee_at_hold(hold_s: float) -> float:
    """Returns the profit fee at a hold, as a share of the profit. The fee is the launch hold curve.

    No tier's discount takes the fee below the curve at this hold. The discounted base is 8% to 10%, and the curve is
    64% at 60 seconds."""
    use_spread_calibration()
    from calib.fee import fee_at
    from caps.pricing import fee_points

    return float(fee_at({h: f for h, f in fee_points()}, hold_s))


def farming_costs(genesis: dict, hold_s: float = 60.0) -> list[dict]:
    """Returns each launch market's cost of counted volume by farming, in basis points of the volume that counts.

    The cost is at the market's first spread band. The markets are sorted with the cheapest first."""
    use_spread_calibration()
    from calib import carrot

    vol = market_vol()
    fee = fee_at_hold(hold_s)
    rows = []
    for m in genesis["markets"]:
        s1 = m["spread_tiers"][0]["tenth_bps"] / 10
        sigma = sigma_1s_bps(vol[m["symbol"]])
        rows.append({"symbol": m["symbol"], "first_band_bps": s1, "sigma_1s_bps": sigma, "fee": fee,
                     "farming_bps": carrot.farming_cost_bps(s1, sigma, fee, hold_s)})
    return sorted(rows, key=lambda r: (r["farming_bps"], r["symbol"]))


def annual_cost(volume: float, farming_bps: float) -> float:
    """Returns what holding a tier of `volume` costs in a year, which is its volume every `WINDOW_DAYS` days at `farming_bps`."""
    return volume * farming_bps / 1e4 * YEAR_DAYS / WINDOW_DAYS


def max_boost_bps(volume: float, farming_bps: float, principal: float, coupon_bps: float) -> int:
    """Returns the largest boost, in whole basis points of the coupon, that a holder cannot profit from earning by farming.

    The boost is the largest whose extra coupon on `principal` in a year is at most what holding the tier by farming
    costs. It is rounded down. The coupon compounds daily, so the function takes the year's extra coupon on the principal at its
    start, as a simple rate. It returns 0 when the principal or the coupon is not positive."""
    if principal <= 0 or coupon_bps <= 0:
        return 0
    extra_rate = annual_cost(volume, farming_bps) / principal  # The most that the boost may add to the principal's rate.
    return math.floor(extra_rate / (coupon_bps / 1e4) * 1e4)


def table(volumes: list[float], farming_bps: float, principal: float, coupon_bps: float, cap_bps: int) -> list[int]:
    """Returns the boost for each tier.

    Tier 0 earns none. A higher tier earns the farm-proof boost for its volume, at most `cap_bps`. A tier's boost is never
    below the boost of the tier before it."""
    out = []
    for tier, volume in enumerate(volumes):
        boost = 0 if tier == 0 else min(cap_bps, max_boost_bps(volume, farming_bps, principal, coupon_bps))
        out.append(max(boost, out[-1] if out else 0))
    return out


def breakeven_principal(volume: float, farming_bps: float, coupon_bps: float, boost_bps: float) -> float:
    """Returns the principal above which farming the tier pays. At that principal, the extra coupon in a year equals the farming cost.

    The function returns infinity when the coupon or the boost is not positive."""
    if coupon_bps <= 0 or boost_bps <= 0:
        return math.inf
    return annual_cost(volume, farming_bps) / (coupon_bps / 1e4 * boost_bps / 1e4)

"""What a volume tier costs to earn by trading, and the boost a holder cannot profit from earning that way.

A holder with notes who wants a tier's boost and does not trade for its own sake can earn the tier's
counted volume by wash trading: opposite positions in two accounts it controls, each held at least the
60 seconds a position must be held to count (`calib.carrot.MIN_HOLD_S`), so that neither is a round trip, which
counts nothing. Each account pays both of its fills' spreads and the profit fee on the gain of the leg that
wins; `calib.carrot.farming_cost_bps` is that cost in bps of the volume counted. A tier counts the trailing
30 days, so holding it takes its volume once every 30 days. The boost is farm-proof for a holder of
principal `P` when the extra coupon it pays on `P` in a year is at most what holding the tier by farming
costs in a year: then the spread and fees the farm pays the house cover the boost it earns.
"""

import csv
import math

from coupon.common import RESEARCH, YEAR_DAYS, use_spread_calibration

WINDOW_DAYS = 30  # the volume tiers count the trailing 30 UTC days
SECONDS_PER_YEAR = YEAR_DAYS * 86_400


def market_vol() -> dict[str, float]:
    """Each market's annualised volatility from the cap study's hourly bars (`market_stats.csv`)."""
    path = RESEARCH / "cap-calibration" / "data" / "derived" / "market_stats.csv"
    with path.open() as fh:
        return {r["symbol"]: float(r["vol_ann_window"]) for r in csv.DictReader(fh)}


def sigma_1s_bps(vol_ann: float) -> float:
    """The one-second standard deviation in bps, spreading the annual figure over every second of the
    calendar year. A market open fewer hours moves more per open second, so this is the smaller, and the
    cheaper to farm, of the two readings."""
    return vol_ann / math.sqrt(SECONDS_PER_YEAR) * 1e4


def fee_at_hold(hold_s: float) -> float:
    """The profit fee at a hold, as a share of the gain: the launch hold curve, and no tier's discount
    reaches below it at this hold (the discounted base is 8% to 10%, the curve 46% at 60 seconds)."""
    use_spread_calibration()
    from calib.fee import fee_at
    from caps.pricing import fee_points

    return float(fee_at({h: f for h, f in fee_points()}, hold_s))


def farming_costs(genesis: dict, hold_s: float = 60.0) -> list[dict]:
    """Each launch market's cost of counted volume by farming, in bps of the volume counted, at its
    first spread band, sorted cheapest first."""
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
    """What holding a tier of `volume` costs a year: its volume every `WINDOW_DAYS`, at `farming_bps`."""
    return volume * farming_bps / 1e4 * YEAR_DAYS / WINDOW_DAYS


def max_boost_bps(volume: float, farming_bps: float, principal: float, coupon_bps: float) -> int:
    """The largest boost, in whole bps of the coupon, whose extra coupon on `principal` in a year is at most
    what holding the tier by farming costs, rounded down. The coupon compounds daily, so the year's extra
    is taken on the principal at its start."""
    if principal <= 0 or coupon_bps <= 0:
        return 0
    extra_rate = annual_cost(volume, farming_bps) / principal  # the most the boost may add to the principal's rate
    return math.floor(extra_rate / (coupon_bps / 1e4) * 1e4)


def table(volumes: list[float], farming_bps: float, principal: float, coupon_bps: float, cap_bps: int) -> list[int]:
    """The boost for each tier: tier 0 earns none, a higher tier the farm-proof boost for its volume,
    at most `cap_bps`, and never below the tier before it."""
    out = []
    for tier, volume in enumerate(volumes):
        boost = 0 if tier == 0 else min(cap_bps, max_boost_bps(volume, farming_bps, principal, coupon_bps))
        out.append(max(boost, out[-1] if out else 0))
    return out


def breakeven_principal(volume: float, farming_bps: float, coupon_bps: float, boost_bps: float) -> float:
    """The principal above which farming the tier pays: the one whose extra coupon in a year equals the
    farming cost."""
    if coupon_bps <= 0 or boost_bps <= 0:
        return math.inf
    return annual_cost(volume, farming_bps) / (coupon_bps / 1e4 * boost_bps / 1e4)

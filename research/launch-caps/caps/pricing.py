"""This module prices the launch bundle as each volume tier pays it, in the terms of the cap study's model.

A volume tier changes three things. It changes how much size an account trades at the best price, how much leverage
the account takes on new risk, and the fee rate past the hold curve. It never changes a spread rate. The tiers of the
launch design are:

| Tier | Best-price size | Initial margin floor | Discount on the fee's base |
|---|---|---|---|
| 0 | a quarter of the first spread bound | 5% (20x) | none |
| 1 | half of the first spread bound | 2% (50x) | none |
| 2 | the first spread bound | none | 10% |
| 3 | two and a half times the first spread bound | none | 20% |

- **Spreads.** An account's first spread band ends at its tier's share of the market's first bound, and at most at the
  second bound. The rates are the genesis's rates, which `spread_bands` converts from tenths of a basis point to basis
  points. Protocol version `V52` and later uses tenths of a basis point. Every fill pays the staircase of bands on the
  slice of the position that it opens or closes. A position that is opened and closed in one order therefore pays the
  staircase twice.
- **The closing clamp.** A close pays at most its market's close-spread ceiling, in protocol version `V40` and later.
  At stress level 0, no band reaches a ceiling, and `check_ceilings` checks this. The clamp therefore never applies in
  a model that prices every fill at level 0. At a higher level, a fill pays at least its level-0 charge, clamp
  included. Pricing every fill at level 0 therefore gives a lower limit on spread income.
- **The fee** is `max(base x (1 - discount), C(hold))`. `C` is the engine's table of the hold curve. The curve is 100%
  for holds up to 10 seconds, and falls to 10% at a hold of 15 minutes. The launch base is 10%.
- **Leverage.** The margin floor sets the initial requirement only, which applies to new risk and to withdrawals.
  Close-outs use the market's own bands. Tier 0's floor gives every market that allows more than 20x leverage a
  flat 5% schedule. The derived data has no client-flow profiles for that schedule, so `with_flat_schedule`
  approximates them from the profiles of the schedule that `with_tier` chooses. At the floor of 5%, that is the 10x schedule.

This module does not simulate the house. `caps/house.py` does that.
"""

from dataclasses import dataclass, replace

import numpy as np

from caps.common import use_spread


@dataclass(frozen=True)
class Tier:
    best_price: float  # The share of the first spread bound at which the account's first band ends.
    margin_floor_bps: int  # The floor of the initial requirement in basis points. Zero means the market's own bands.
    discount: float  # The share that the tier takes off the fee's base.
    margin_discount: float = 0.0  # The share that the tier takes off every band of the initial requirement.


DESIGNS = {
    "launch": {0: Tier(0.25, 500, 0.0), 1: Tier(0.5, 200, 0.0), 2: Tier(1.0, 0, 0.10), 3: Tier(2.5, 0, 0.20)},
    # In the discount design, tier 0 trades at each market's own bands. Tiers 1 to 3 take a discount off those bands.
    "discount": {0: Tier(0.25, 0, 0.0), 1: Tier(0.5, 0, 0.0, 0.10), 2: Tier(1.0, 0, 0.10, 0.20), 3: Tier(2.5, 0, 0.20, 0.30)},
}
TIERS = dict(DESIGNS["launch"])


def use_design(name: str, discounts: dict[int, float] | None = None) -> None:
    """Sets the tiers that the stages price to the design `name`: `launch`, which uses margin floors, or `discount`, which uses discounted bands.

    `discounts` maps a tier to a margin discount as a share. Each entry replaces the design's own discount for that tier."""
    TIERS.clear()
    TIERS.update(DESIGNS[name])
    for tier, share in (discounts or {}).items():
        TIERS[tier] = replace(TIERS[tier], margin_discount=share)


CURVE = (10.0, 900.0)  # The hold curve as two holds in seconds. The full fee applies up to the first, and the fee falls to 10% at the second.


def fee_points() -> tuple:
    """Returns the hold curve `CURVE` as the engine's table of points (`calib.fee.curve_points`)."""
    use_spread()
    from calib.fee import curve_points

    return curve_points(*CURVE)


def fee_schedule(tier: int, params: dict):
    """Returns the tier's profit fee as the cap model charges it (`accounting.HoldFee`)."""
    from model.accounting import HoldFee

    return HoldFee(points=fee_points(), base_bps=params["profit_fee_bps"], discount=TIERS[tier].discount)


def spread_bands(spec: dict, tier: int) -> tuple:
    """Returns a market's spread bands for an account at `tier`, as pairs of an upper limit and a rate in basis points.

    The last pair has `None` as its limit. The first band ends at the tier's share of the first bound, and at most at
    the second bound. When that share reaches the second bound, the first band runs to the second bound and the
    second band is dropped."""
    tiers = spec["spread_tiers"]
    bands = [(None if "up_to" not in t else float(t["up_to"]), t["tenth_bps"] / 10) for t in tiers]
    if len(bands) > 1:
        first = bands[0][0] * TIERS[tier].best_price
        second = bands[1][0]
        bands[0] = (first if second is None else min(first, second), bands[0][1])
        if second is not None and bands[0][0] >= second:
            bands = [(second, bands[0][1])] + bands[2:]
    return tuple(bands)


def check_ceilings(genesis: dict) -> dict[str, tuple[float, int]]:
    """Returns each market's widest level-0 band and its close-spread ceiling, both in basis points.

    A market with no ceiling has `None` as its ceiling. The function raises `ValueError` when stress level 0 is not
    the bands alone, and when a band reaches its market's ceiling. A close at level 0 would then be clamped, and
    this model's spreads would overstate what the house earns."""
    ceilings = {c["market"]: c["max_close_spread_bps"] for c in genesis["close_spread_ceilings"]}
    levels = genesis["params"]["stress_levels"]
    if levels[0]["min_spread_bps"] != 0 or levels[0]["size_spread_multiplier_bps"] != 10_000:
        raise ValueError("stress level 0 is not the bands alone")
    out = {}
    for m in genesis["markets"]:
        widest = max(t["tenth_bps"] for t in m["spread_tiers"]) / 10
        ceiling = ceilings.get(m["id"])
        if ceiling is not None and widest >= ceiling:
            raise ValueError(f"{m['symbol']}: a level-0 band of {widest} bps reaches its {ceiling} bps ceiling")
        out[m["symbol"]] = (widest, ceiling)
    return out


def initial_bands(margin_tiers: list[dict], floor_bps: int) -> list[dict]:
    """Returns a market's margin bands for new risk under a tier's floor. Each band is at least `floor_bps`, and adjacent equal bands are merged."""
    out = []
    for t in margin_tiers:
        band = {"bps": max(t["bps"], floor_bps)} | ({"up_to": t["up_to"]} if "up_to" in t else {})
        if out and out[-1]["bps"] == band["bps"]:
            out[-1] = band  # The merged band runs to the later band's limit.
        else:
            out.append(band)
    return out


def bin_leverage(flow_rows: list[dict]) -> dict:
    """Returns the margin-weighted mean leverage E[L] of each leverage bin in the paper-trading flow.

    The key is a pair of the flow's kind and the bin's label. The value is the bin's total notional divided by its total
    margin. Each total is the sum over the rows of `papertrade_flow.csv`."""
    out = {}
    for r in flow_rows:
        n, m = out.get((r["kind"], r["leverage_bin"]), (0.0, 0.0))
        out[(r["kind"], r["leverage_bin"])] = (n + float(r["notional_usd"]), m + float(r["margin_usd"]))
    return {k: n / m for k, (n, m) in out.items()}


def straddling_leverage(source_ratio: float, source_max: float, target_max: float, bin_high: float, mean: float) -> float:
    """Estimates E[min(L, target_max)] for a paper-trading leverage bin whose leverage runs up to `bin_high`.

    The estimate uses two values. `source_ratio` is E[min(L, source_max)], which is what the bin buys on the source
    schedule. `mean` is E[L]. Let `g(c)` be E[min(L, c)]. The function `g` is concave, and it reaches E[L] at the
    bin's top. The chord from `source_max` to the bin's top is therefore a lower limit of `g(target_max)`.

    Three upper limits also hold. Because `min(L, c) <= c / source_max * min(L, source_max)`, the value is at most
    `source_ratio * target_max / source_max`. It is at most E[L], and at most `target_max`. The estimate is the
    midpoint of the chord's lower limit and the smallest of the upper limits.

    The function raises `ValueError` unless `source_max < target_max < bin_high`."""
    if not source_max < target_max < bin_high:
        raise ValueError("the target's maximum must lie between the source's and the bin's top")
    lower = source_ratio + (mean - source_ratio) * (target_max - source_max) / (bin_high - source_max)
    upper = min(source_ratio * target_max / source_max, mean, target_max)
    return (lower + upper) / 2


def with_flat_schedule(flow, rate_bps: int, source: list[dict], means: dict, labels: list[str]):
    """Returns `flow` with `capped` profiles added for a single band at `rate_bps`, under the key `str(rate_bps)`.

    The profiles are approximated from those of the bands `source`, whose first rate is higher than `rate_bps`.
    `means` is the result of `bin_leverage`, and `labels` lists the leverage bins in the flow's bucket order. The
    function raises `ValueError` when the flat schedule would not allow more leverage than the source's first band.

    Each kind of flow gets its own profile, in two parts. The first part is leverage:

    - A bin whose lowest leverage is at least the new maximum buys exactly the new maximum per unit of margin. No band
      cuts it.
    - Any other bin buys `straddling_leverage`, which raises `ValueError` unless the new maximum lies between the
      source's maximum and the bin's top.

    The second part is the sizes of positions:

    - A position no larger than the source's first bound sat at the source's maximum leverage or below it. Its
      notional scales by the kind's change in notional per unit of margin.
    - A larger position was cut by the source's bands. Its margin buys the new maximum per unit of margin."""
    from model.flow import margin_for_notional, schedule_key

    key, src = str(rate_bps), schedule_key(source)
    cap, src_cap = 1e4 / rate_bps, 1e4 / source[0]["bps"]
    if cap <= src_cap:
        raise ValueError("the flat schedule must allow more leverage than the source's first band")
    sizes, leverage = dict(flow.sizes), dict(flow.leverage)
    for kind in ("directional", "hedged"):
        old = flow.leverage[(kind, "capped", src)]
        new = old.copy()
        for b, label in enumerate(labels):
            lo, hi = (float(x) for x in label.split("-"))
            new[b] = cap if lo >= cap else straddling_leverage(old[b], src_cap, cap, hi, means[(kind, label)])
        margin = np.array([sum(c.margin_share for c in flow.classes if c.kind == kind and c.bucket == b) for b in range(len(labels))])
        scale = float((margin * new).sum() / (margin * old).sum())
        bounds, shares = flow.sizes[(kind, "capped", src)]
        moved = np.where(bounds <= float(source[0]["up_to"]), bounds * scale, cap * margin_for_notional(bounds, source))
        sizes[(kind, "capped", key)] = (np.maximum.accumulate(moved), shares)
        leverage[(kind, "capped", key)] = new
    return replace(flow, sizes=sizes, leverage=leverage)


def discounted_bands(margin_tiers: list[dict], discount: float) -> list[dict]:
    """Returns a market's margin bands with the rate of every band lowered by the share `discount`."""
    out = []
    for t in margin_tiers:
        bps = round(t["bps"] * (1 - discount), 6)
        out.append({"bps": int(bps) if bps == int(bps) else bps} | ({"up_to": t["up_to"]} if "up_to" in t else {}))
    return out


def with_discount(flow, source: list[dict], tiers: list[dict], means: dict, labels: list[str]):
    """Returns `flow` with `capped` profiles added for the bands `tiers`, which are the bands of `source` with every rate lowered by one factor.

    The profiles are approximated from those of `source`. The function returns `flow` unchanged when the two schedules
    are the same, or when `flow` already has profiles for the new one.

    The flow is carried over by margin. The same margin therefore buys more notional under cheaper bands, but at most
    `1 / (1 - discount)` times as much. Each band's cost falls by that factor, and the cost of larger positions rises
    with their size.

    Each kind of flow gets its own profile, in two parts. The first part is leverage, for each bin:

    - A bin whose top is at or below the old first band's maximum buys what it bought before.
    - A bin whose lowest leverage is at least the new maximum buys the new maximum.
    - A bin whose top is above the old maximum and at most the new maximum buys its mean leverage.
    - Any other bin straddles the new maximum, and it buys `straddling_leverage`.
    - Finally, any bin that the first rule did not leave unchanged buys at most `1 / (1 - discount)` times what it bought on the source. A bin may buy less than
      its maximum on the source because its larger positions pay higher bands. This limit keeps the effect of
      those bands.

    The second part is the sizes of positions:

    - A position no larger than the old first bound sat at the old maximum leverage or below it. Its notional scales
      by the kind's change in notional per unit of margin.
    - A larger position was cut by the old bands. Its margin buys what the new bands give (`banded_notional`)."""
    from model.flow import banded_notional, margin_for_notional, schedule_key

    key, src = schedule_key(tiers), schedule_key(source)
    if key == src or any((k, "capped", key) in flow.sizes for k in ("directional", "hedged")):
        return flow
    cap, new_cap = 1e4 / source[0]["bps"], 1e4 / tiers[0]["bps"]
    sizes, leverage = dict(flow.sizes), dict(flow.leverage)
    for kind in ("directional", "hedged"):
        old = flow.leverage[(kind, "capped", src)]
        new = old.copy()
        for b, label in enumerate(labels):
            lo, hi = (float(x) for x in label.split("-"))
            if hi <= cap:
                continue
            if lo >= new_cap:
                new[b] = new_cap
            elif hi <= new_cap:
                new[b] = means[(kind, label)]
            else:
                new[b] = straddling_leverage(old[b], cap, new_cap, hi, means[(kind, label)])
            new[b] = min(new[b], old[b] * new_cap / cap)  # The same margin buys at most `1 / (1 - discount)` times as much notional.
        margin = np.array([sum(c.margin_share for c in flow.classes if c.kind == kind and c.bucket == b) for b in range(len(labels))])
        scale = float((margin * new).sum() / (margin * old).sum())
        bounds, shares = flow.sizes[(kind, "capped", src)]
        first = float(source[0]["up_to"]) if "up_to" in source[0] else float("inf")
        moved = np.where(bounds <= first, bounds * scale, banded_notional(margin_for_notional(bounds, source), tiers))
        sizes[(kind, "capped", key)] = (np.maximum.accumulate(moved), shares)
        leverage[(kind, "capped", key)] = new
    return replace(flow, sizes=sizes, leverage=leverage)


def with_tier(markets, flow, specs: list[dict], tier: int, means: dict, labels: list[str]):
    """Returns the cap model's markets and flow for accounts at `tier`.

    Each market's schedule key identifies its initial-margin bands under the tier's floor and discount. The returned
    flow has profiles for any new schedule. The close-out uses each market's first band (`markets.margin_rate`).
    The function raises `NotImplementedError` when a floor gives a market more than one band, and those bands differ from
    the market's current schedule."""
    from model.flow import schedule_key

    floor, discount = TIERS[tier].margin_floor_bps, TIERS[tier].margin_discount
    if discount:
        by_symbol = {s["symbol"]: s for s in specs}
        keys = []
        for symbol in markets.symbols:
            source = by_symbol[symbol]["margin_tiers"]
            bands = discounted_bands(source, discount)
            flow = with_discount(flow, source, bands, means, labels)
            keys.append(schedule_key(bands))
        return replace(markets, schedule=keys), flow
    if floor == 0:
        return markets, flow
    by_symbol = {s["symbol"]: s for s in specs}
    keys = []
    for symbol, key in zip(markets.symbols, markets.schedule):
        bands = initial_bands(by_symbol[symbol]["margin_tiers"], floor)
        if schedule_key(bands) == key:
            keys.append(key)
            continue
        if len(bands) != 1:
            raise NotImplementedError(f"{symbol}: tier {tier}'s bands {schedule_key(bands)} have no client-flow profile")
        if ("directional", "capped", schedule_key(bands)) not in flow.sizes:
            source = max((s["margin_tiers"] for s in specs if s["margin_tiers"][0]["bps"] > floor and "up_to" in s["margin_tiers"][0]),
                         key=lambda t: (-t[0]["bps"], float(t[0]["up_to"])))
            flow = with_flat_schedule(flow, floor, source, means, labels)
        keys.append(schedule_key(bands))
    return replace(markets, schedule=keys), flow

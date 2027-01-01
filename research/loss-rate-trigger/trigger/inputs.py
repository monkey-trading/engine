"""This module reads the inputs of the sibling studies and sets the values that this study runs at.

The study reads three sibling studies in place:

- `research/cap-calibration` provides the hourly bars, the client flow and its reshaping to the target flow, which
  goes through `calib.target` of `research/spread-calibration`.
- `research/rogue-operator` provides the 50 ms trade grids of the sampled hours and their weights for a year.
- `research/spread-calibration` provides the fee function on the engine's table (`calib.fee`). It also provides the
  measured takes of the attack classes, from that study's `owner_*` results (`results/owner_*.json`).

The cap-calibration and rogue-operator studies both name their code `model`, so a process imports only one of them.
`calib.common.use` enforces this. This study's own code is named `trigger`.

This module does not simulate any flow. `trigger/honest.py` does that."""

import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
SPREAD = RESEARCH / "spread-calibration"
CAP = RESEARCH / "cap-calibration"
GENESIS = RESEARCH.parent / "config" / "production-genesis.toml"
if str(SPREAD) not in sys.path:
    sys.path.insert(1, str(SPREAD))

# The hold curve as two holds in seconds. The full fee applies up to the first hold, and the fee falls to the base at
# the second hold, which is 15 minutes. Past the curve, the fee is the base of 10% less the tier's discount. Honest flow
# pays tier 3's fee, which is the least that any tier pays. The honest share of the spread-calibration study does the same.
CURVE = (10.0, 900.0)
HONEST_TIER = 3
# The share that a run takes off every margin band that honest accounts post margin on. A run may set it to zero. When
# a run sets it, close-outs read the market's own bands, and the buffer is the balance less half of that requirement.
# When it is `None`, the buffer is half the balance.
DISCOUNT = None
LAUNCH_CAPS = RESEARCH / "launch-caps"
STEADY_DAYS = 7  # The number of days that define the cap study's steady state, which is the mean of the reference venue's last seven full days.


def genesis() -> dict:
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]


def fee_fn(tier: int = HONEST_TIER, base: float = 0.10, curve: tuple = CURVE):
    """Returns a function from a hold in seconds to the fee share that a winning close at that hold pays at `tier`.

    The fee share is `max(base x (1 - discount), C(hold))`. The discount is the launch discount of `tier`. `C` is the table
    that `calib.fee.curve_points` builds from `curve`."""
    from calib import fee

    points = fee.curve_points(*curve)
    discount = fee.LAUNCH_DISCOUNTS[tier]
    return lambda hold_s: fee.d7(hold_s, base, discount, points)


def spread_tiers(spec: dict) -> list:
    """Returns a market's size-spread bands as pairs of an upper limit in US dollars and a rate as a fraction.

    The genesis gives the rates in tenths of a basis point, which protocol version `V52` and later uses. The last band
    has an infinite limit."""
    return [(float(t.get("up_to", "inf")), t["tenth_bps"] / 1e5) for t in spec["spread_tiers"]]


def cap_flow(target: bool):
    """Returns the cap study's bars and flow on the genesis's markets.

    The result is a tuple of the symbols, the bars, the flow, the market mix, the open hours a week of each market, and
    the genesis's specs. When `target` is true, the flow is reshaped to the target client (`calib.target`). The
    function raises `ValueError` when a genesis market has no hourly bars."""
    import csv

    import numpy as np
    from calib import target as target_flow
    from calib.common import use

    use("cap")
    from model import prices
    from model.flow import load, load_mix, with_genesis_profiles

    derived = CAP / "data" / "derived"
    bars, symbols = prices.load_bars(derived / "hourly_bars.npz")
    g = genesis()
    by_symbol = {m["symbol"]: m for m in g["markets"]}
    keep = [i for i, s in enumerate(symbols) if s in by_symbol]
    missing = sorted(set(by_symbol) - {symbols[i] for i in keep})
    if missing:
        raise ValueError(f"genesis markets with no hourly bars: {missing}")
    bars, symbols = bars[:, keep], [symbols[i] for i in keep]
    specs = [by_symbol[s] for s in symbols]
    flow = with_genesis_profiles(load(derived), specs)
    if DISCOUNT:
        flow = discounted_flow(flow, specs, derived)
    if target:
        with (derived / "papertrade_holding.csv").open() as fh:
            flow = target_flow.target_flow(flow, list(csv.DictReader(fh)))
    open_hours = (bars[:, :, 0] != prices.CLOSED).sum(axis=0) / (bars.shape[0] / prices.WEEK)
    return symbols, bars, flow, load_mix(derived, symbols), np.asarray(open_hours), specs


def discounted_flow(flow, specs: list, derived):
    """Returns `flow` with the profiles of every market's bands lowered by `DISCOUNT`, as the launch caps study builds them (`caps.pricing.with_discount`)."""
    import csv

    if str(LAUNCH_CAPS) not in sys.path:
        sys.path.append(str(LAUNCH_CAPS))
    from caps import pricing

    with (derived / "papertrade_flow.csv").open() as fh:
        rows = list(csv.DictReader(fh))
    labels = sorted({r["leverage_bin"] for r in rows}, key=lambda b: int(b.split("-")[0]))
    means = pricing.bin_leverage(rows)
    for spec in specs:
        flow = pricing.with_discount(flow, spec["margin_tiers"], pricing.discounted_bands(spec["margin_tiers"], DISCOUNT), means, labels)
    return flow


def initial_bands(spec: dict) -> list:
    """Returns the bands that a market's accounts post margin on, which are the genesis's bands lowered by `DISCOUNT`."""
    if not DISCOUNT:
        return spec["margin_tiers"]
    if str(LAUNCH_CAPS) not in sys.path:
        sys.path.append(str(LAUNCH_CAPS))
    from caps import pricing

    return pricing.discounted_bands(spec["margin_tiers"], DISCOUNT)


def market_flows(symbols, flow, mix, open_hours, specs, daily_margin: float) -> dict:
    """Returns each market's `MarketFlow` when accounts open `daily_margin` of margin a day across all markets.

    A market receives its share of the margin from `mix`. The margin is spread over the market's open seconds."""
    import numpy as np
    from model.flow import schedule_key

    from trigger import honest

    out = {}
    for sym, share, hours, spec in zip(symbols, mix, open_hours, specs):
        bands = initial_bands(spec)
        key = schedule_key(bands)
        margin_per_s = daily_margin * share * 7 / hours / 3600
        classes = []
        for c in flow.classes:
            mu, sigma = honest.lognormal_hold(c.mean_hold_h, c.mean_sqrt_hold_h)
            churn = c.hold_h == 0
            classes.append(honest.FlowClass(
                kind=c.kind, notional_per_s=margin_per_s * c.margin_share * float(flow.leverage[(c.kind, "capped", key)][c.bucket]),
                mu=mu, sigma=sigma, min_hold_s=max(c.min_hold_s, 1.0) if churn else 3600.0,
                max_hold_s=3600.0 if churn else np.inf, long_share=c.long_share,
                leverage=float(flow.leverage[(c.kind, "capped", key)][c.bucket])))
        sizes = {kind: honest.count_sizes(*flow.sizes[(kind, "capped", key)], bands) for kind in ("directional", "hedged")}
        out[sym] = honest.MarketFlow(sym, bands, spread_tiers(spec), tuple(classes), sizes, closeout_tiers=spec["margin_tiers"] if DISCOUNT is not None else None)
    return out


def steady_margin(flow) -> float:
    return float(flow.daily_margin[-STEADY_DAYS:].mean())


ROGUE_DATA = RESEARCH / "rogue-operator" / "data" / "derived"


def grid_hours():
    """Returns the sampled hours of the rogue-operator study as tuples of market, hour, stratum, log index, grid step and lead.

    The log index is on the study's 50 ms grid. The grid step is in seconds. The lead is the number of steps before the
    hour. The function reads the data in the way that `model.paths.load_hours` of that study reads it. It does not import
    that study's `model`, because a process that shares the cap study's `model` cannot import both."""
    import json

    import numpy as np

    z = np.load(ROGUE_DATA / "grids.npz")
    meta = [m for m in json.loads((ROGUE_DATA / "grids.json").read_text()) if m["venue"] == "coinbase"]
    step_s = float(z["step_ms"]) / 1000
    lead = int(round(float(z["lead_s"]) / step_s))
    x = np.log(np.cumsum(z["coinbase"].astype(np.int64), axis=1) / 100.0)
    return [(m["market"], m["hour"], m["stratum"], x[i], step_s, lead) for i, m in enumerate(meta)]


def grid_weights() -> dict:
    """Returns a dictionary from a market and a stratum to the number of hours in a year that each sampled hour of that stratum stands for."""
    import json

    sample = json.loads((ROGUE_DATA / "sample.json").read_text())
    counts = {}
    for market, _, stratum, *_ in grid_hours():
        counts[(market, stratum)] = counts.get((market, stratum), 0) + 1
    out = {}
    for market, v in sample["markets"].items():
        for k, s in enumerate(v["strata"]):
            out[(market, k)] = s["hours"] / counts[(market, k)] * 8760 / v["year_hours"]
    return out

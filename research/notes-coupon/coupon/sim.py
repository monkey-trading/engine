"""The cap study's house simulation at the production caps, with the house's capital as a lane.

A lane is the house's gross capital: the liquidity floor of junior equity plus the notes' claims, which
at coverage k is `floor * (1 + k)`. Every lane trades on the same paths under the genesis's exposure
caps, each the larger of its share of NAV and its dollar floor, so a larger lane carries the caps the
notes lift. Two runs answer different questions:

- `unswept` leaves everything the house earns in it and records each day's NAV. A day's change in NAV
  is the house's trading result that day (spread, profit fee, financing and the clients' gains and
  losses, marked), which `tranche.py` carries through the notes' coupon and the distributions.
- `swept` distributes, at each epoch's end, the NAV above the lane's capital, as an epoch close does
  with the notes absent, and reports the income and the flow the caps refused.
"""

import csv
from dataclasses import replace

import numpy as np

from coupon.common import DATA, use_launch_caps, use_spread_calibration

TIERS = (0, 3)  # the ends of the volume-tier range, as `research/launch-caps` runs them
FLOWS = ("current", "target")
DAYS = 90
EPOCH_H = 24  # the staking epoch, one day (`ops/runbooks/production-deployment.toml`)
VARIANTS = {  # name -> scenario changes (`research/launch-caps/caps/house.py`'s sensitivities, and more flow)
    "baseline": {}, "flow x0.25": {"flow_scale": 0.25}, "no farming": {"hedged_scale": 0.0},
    "vol x2": {"vol_scale": 2.0}, "one client direction": {"common_direction": True},
    "flow x4": {"flow_scale": 4.0}, "flow x10": {"flow_scale": 10.0},
}
KEEP = ("daily_nav", "min_nav", "min_cash", "ever_negative", "spread_income", "fee", "financing", "bad_debt", "nav_end", "distributed",
        "refused", "desired_directional", "filled")


def target_flow(flow, derived):
    """The cap study's flow reshaped to the owner's target client (`calib.target`)."""
    use_spread_calibration()
    from calib import target

    with (derived / "papertrade_holding.csv").open() as fh:
        return target.target_flow(flow, list(csv.DictReader(fh)))


def production_caps(markets, genesis: dict) -> tuple[np.ndarray, float]:
    """Each market's dollar cap floor, in `markets.symbols` order, and the total floor, from the genesis."""
    floors = {m["symbol"]: float(m["house_cap_floor"]) for m in genesis["markets"]}
    return np.array([floors[s] for s in markets.symbols]), float(genesis["params"]["house_total_cap_floor"])


def run(tier: int, flow_kind: str, variant: str, capitals: list[float], paths: int, sweep_h: int, workers: int, seed: int = 1) -> dict:
    """One run: every capital in `capitals` as a lane on the same `paths`, at `tier` and `flow_kind`
    under the scenario changes `variant` names, swept every `sweep_h` hours or, at 0, not at all.
    Returns the arrays in `KEEP`, each (paths, lanes) but `daily_nav`, (paths, lanes, days)."""
    use_launch_caps()
    from caps import house
    from caps.common import genesis

    bars, flow, markets, priced = house.inputs(tier)
    if flow_kind == "target":
        flow = target_flow(flow, house.derived())
    from model import retained, simulate

    n = len(markets.symbols)
    floors, total = production_caps(markets, genesis())
    lanes = len(capitals)
    scenario = replace(house.scenario(tier, priced, paths, retained.batch_paths(n), seed=seed, **VARIANTS[variant]),
                       name=f"tier {tier} {flow_kind} {variant}", sweep_epoch_h=sweep_h, days=DAYS)
    markets = replace(markets, shared=np.ones(n))
    (out,) = simulate.run_many([(scenario, markets, bars, flow, np.tile(floors, (lanes, 1)), np.full(lanes, total), np.asarray(capitals, float))],
                               retained.workers_for(n, workers))
    return {k: out[k] for k in KEEP if k in out}


def save(name: str, capitals: list[float], result: dict) -> None:
    DATA.mkdir(exist_ok=True)
    np.savez_compressed(DATA / f"{name}.npz", capitals=np.asarray(capitals), **{k: np.asarray(v) for k, v in result.items()})


def load(name: str) -> dict:
    with np.load(DATA / f"{name}.npz") as z:
        return {k: z[k] for k in z.files}

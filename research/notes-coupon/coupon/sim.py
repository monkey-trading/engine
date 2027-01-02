"""This module runs the cap study's house simulation at the production caps, with the house's capital as a lane.

A lane is the house's gross capital. It is the liquidity floor of junior equity plus the notes' claims. At coverage k,
it is `floor * (1 + k)`. Every lane trades on the same paths under the genesis's exposure caps. Each cap is the larger of
its share of NAV and its dollar floor, so a larger lane carries the caps that the notes lift.

Two kinds of run answer different questions:

- An `unswept` run leaves everything that the house earns in the house, and records each day's NAV. A day's change in NAV
  is the house's trading result that day. It includes the spread, the profit fee, financing, and the clients' gains and
  losses, marked to market. `tranche.py` carries that result through the notes' coupon and the distributions.
- A `swept` run distributes the NAV above the lane's capital at the end of each epoch, as an epoch close does when no notes
  exist. It reports the income and the flow that the caps refused.

This module does not carry the notes through the results. `coupon/tranche.py` does that."""

import csv
from dataclasses import replace

import numpy as np

from coupon.common import DATA, use_launch_caps, use_spread_calibration

TIERS = (0, 3)  # The two ends of the volume-tier range, which `research/launch-caps` also runs.
FLOWS = ("current", "target")
DAYS = 90
EPOCH_H = 24  # The staking epoch in hours, which is one day (`ops/runbooks/production-deployment.toml`).
VARIANTS = {  # Each name maps to scenario changes. They are the sensitivities of `research/launch-caps/caps/house.py` except the target flow, which `flow_kind` selects. They also include two cases with more flow.
    "baseline": {}, "flow x0.25": {"flow_scale": 0.25}, "no farming": {"hedged_scale": 0.0},
    "vol x2": {"vol_scale": 2.0}, "one client direction": {"common_direction": True},
    "flow x4": {"flow_scale": 4.0}, "flow x10": {"flow_scale": 10.0},
}
KEEP = ("daily_nav", "min_nav", "min_cash", "ever_negative", "spread_income", "fee", "financing", "bad_debt", "nav_end", "distributed",
        "refused", "desired_directional", "filled")


def target_flow(flow, derived):
    """Returns the cap study's flow reshaped to the target client (`calib.target`)."""
    use_spread_calibration()
    from calib import target

    with (derived / "papertrade_holding.csv").open() as fh:
        return target.target_flow(flow, list(csv.DictReader(fh)))


def production_caps(markets, genesis: dict) -> tuple[np.ndarray, float]:
    """Returns each market's dollar cap floor, in the order of `markets.symbols`, and the total floor. Both come from the genesis."""
    floors = {m["symbol"]: float(m["house_cap_floor"]) for m in genesis["markets"]}
    return np.array([floors[s] for s in markets.symbols]), float(genesis["params"]["house_total_cap_floor"])


def run(tier: int, flow_kind: str, variant: str, capitals: list[float], paths: int, sweep_h: int, workers: int, seed: int = 1) -> dict:
    """Runs every capital in `capitals` as a lane on the same `paths`, at `tier` and `flow_kind`.

    The scenario changes are those that `variant` selects in `VARIANTS`. The run is swept every `sweep_h` hours, or not
    swept when `sweep_h` is 0. The function returns the arrays in `KEEP` that the run records. Each array has the shape
    (paths, lanes), except `daily_nav`, which has the shape (paths, lanes, days)."""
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
    """Saves a run's capitals and result arrays to `name.npz` in the data directory."""
    DATA.mkdir(exist_ok=True)
    np.savez_compressed(DATA / f"{name}.npz", capitals=np.asarray(capitals), **{k: np.asarray(v) for k, v in result.items()})


def load(name: str) -> dict:
    """Returns the arrays that `save` wrote to `name.npz`, keyed by name."""
    with np.load(DATA / f"{name}.npz") as z:
        return {k: z[k] for k in z.files}

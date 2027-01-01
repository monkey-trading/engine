"""This module runs the cap study's floor calibration at the launch pricing bundle, for accounts at one volume tier.

The stages run in the way that `research/cap-calibration` runs them. Each fill is priced through its market's spread
bands at the tier's best-price size, and each close pays the tier's fee (`caps/pricing.py`).

The derived flow has no account volumes, so the share of the flow at each tier is unknown. Each stage in the launch design therefore
runs at the two ends of the tier range. At tier 0, every account is a fresh wallet. It pays the most spread and fee, and
it takes at most 20x leverage. At tier 3, every account pays the least and takes each market's own leverage.

The two ends matter because every account starts at tier 0, and tier 2 needs counted volume on at least five days. The
house's first days, when the floors carry the house, are therefore tier 0's.

In the launch design, a floor set meets a target only if it meets the target at both ends. `propose` applies this rule. The
discount design runs at all four tiers, and a floor set must then meet the target at each of them.

This module does not define the tiers or price fills. `caps/pricing.py` does that. The `run.py` stages call this
module and write the results.
"""

import csv
import json
from dataclasses import replace

import numpy as np

from caps import pricing
from caps.common import STUDIES, genesis, use

BRACKET = (0, 3)  # The tiers that the stages run at, which are the two ends of the tier range. The discount design sets all four tiers.
UNIFORM_FLOORS = (1e5, 3e5, 1e6, 3e6, 1e7, 3e7)  # The floors in US dollars that the joint run applies to every market alike.
TARGET = 0.01  # The largest probability that a proposed floor set may allow for the measure that it targets. The measures are `p_short`, the probability that house cash goes below zero, and `p_ever`, the probability that NAV goes below zero.


def derived():
    """Returns the directory of the cap study's derived data."""
    return STUDIES["cap"] / "data" / "derived"


def inputs(tier: int):
    """Returns the cap model's bars, flow and markets for accounts at `tier`, and the scenario fields that price its fills.

    The markets are the 34 launch markets that the genesis lists, with the genesis's margins. The scenario fields hold
    the tier's spread bands and fee schedule. The function raises an error when a genesis market has no hourly bars."""
    use("cap")
    from model import prices, simulate
    from model.expansion import require_profiles
    from model.flow import load, load_mix, with_genesis_profiles

    g = genesis()
    path = derived()
    bars, symbols = prices.load_bars(path / "hourly_bars.npz")
    listed = {m["symbol"] for m in g["markets"]}
    missing = sorted(listed - set(symbols))
    if missing:
        raise ValueError(f"no hourly bars for genesis markets {missing}")
    keep = [i for i, s in enumerate(symbols) if s in listed]
    bars, symbols = bars[:, keep], [symbols[i] for i in keep]
    specs = [m for m in g["markets"] if m["symbol"] in symbols]
    flow = with_genesis_profiles(load(path), specs)
    with (path / "benchmarks.csv").open() as fh:
        benchmarks = {r["benchmark"]: float(r["bps"]) for r in csv.DictReader(fh)}
    markets = simulate.load_markets(g, symbols, load_mix(path, symbols), bars, benchmarks)
    with (path / "papertrade_flow.csv").open() as fh:
        rows = list(csv.DictReader(fh))
    labels = sorted({r["leverage_bin"] for r in rows}, key=lambda b: int(b.split("-")[0]))
    markets, flow = pricing.with_tier(markets, flow, specs, tier, pricing.bin_leverage(rows), labels)
    require_profiles(markets, flow)
    pricing.check_ceilings(g)
    by_symbol = {s["symbol"]: s for s in specs}
    priced = {"spread_bands": tuple(pricing.spread_bands(by_symbol[s], tier) for s in markets.symbols),
              "fee_schedule": pricing.fee_schedule(tier, g["params"])}
    return bars, flow, markets, priced


def scenario(tier: int, priced: dict, paths: int, batch_paths: int, seed: int = 1, **changes):
    """Returns the cap model's scenario for `tier`, with the pricing fields in `priced` and any `changes` to other fields."""
    from model import simulate

    return simulate.Scenario(name=f"tier {tier}", seed=seed, paths=paths, batch_paths=batch_paths, **priced, **changes)


def read_rows(path) -> list[dict]:
    """Reads a CSV file into rows, and converts each value that reads as a number to a float."""
    with open(path) as fh:
        rows = list(csv.DictReader(fh))
    for row in rows:
        for k, v in row.items():
            try:
                row[k] = float(v)
            except ValueError:
                pass
    return rows


def genesis_floors(symbols: list[str]) -> np.ndarray:
    """Returns the genesis's `house_cap_floor` of each market in `symbols`, in the order of `symbols`."""
    by_symbol = {m["symbol"]: float(m["house_cap_floor"]) for m in genesis()["markets"]}
    return np.array([by_symbol[s] for s in symbols])


def candidate_lanes(sweeps: dict[int, list[dict]], symbols: list[str], launch: bool = False) -> list[tuple[str, float, np.ndarray]]:
    """Returns every floor set that the joint run compares, as tuples of family, level and floors.

    The sets are the risk-level floors of each measure from each end's per-market sweep (`experiments.level_floors`),
    and the uniform floors in `UNIFORM_FLOORS`. When `launch` is true, the genesis's own floors are added as the
    family `genesis`."""
    from model import experiments

    out = []
    for tier, sweep in sweeps.items():
        for key in experiments.MEASURES:
            for level, floors in zip(experiments.LEVELS, experiments.level_floors(sweep, symbols, key)):
                out.append((f"{key}@tier{tier}", float(level), floors))
    for floor in UNIFORM_FLOORS:
        out.append(("uniform", floor, np.full(len(symbols), floor)))
    if launch:
        out.append(("genesis", 0.0, genesis_floors(symbols)))
    return out


def joint(scenario, markets, bars, flow, lanes: list[tuple[str, float, np.ndarray]], workers: int) -> list[dict]:
    """Runs all markets together on the same paths at every floor set in `lanes`, and returns one row for each lane.

    A floor set that appears in more than one lane is run once."""
    from model import experiments, simulate

    unique, index = distinct([f for _, _, f in lanes])
    (out,) = simulate.run_many([(replace(scenario, name=f"{scenario.name} joint"), markets, bars, flow, unique, unique.sum(axis=1))], workers)
    rows = experiments.joint_rows(markets, out, unique, unique.sum(axis=1), list(range(len(unique))))
    return [{"family": family, **rows[i], "level": level} for (family, level, _), i in zip(lanes, index)]


def distinct(floor_sets: list[np.ndarray]) -> tuple[np.ndarray, list[int]]:
    """Returns the distinct floor sets as an array with one row for each set, and the row of each given set in that array."""
    unique, index = np.unique(np.array(floor_sets), axis=0, return_inverse=True)
    return unique, [int(i) for i in np.ravel(index)]


REFUSAL_LIMIT = 0.01  # A floor set serves a market's flow when it refuses at most this share of the market's directional notional over 90 days. `model/retained.py` in the cap study uses the same limit.


def worst_market_refusal(row: dict) -> float:
    """Returns the largest share of any one market's directional opening notional that the floor set refuses over the 90 days."""
    refused = row["refused_by_market"]
    refused = json.loads(refused) if isinstance(refused, str) else refused
    return max(refused.values())


def propose(joints: dict[int, list[dict]], key: str, target: float = TARGET, refusal: float = REFUSAL_LIMIT) -> dict | None:
    """Returns the proposed floor set, or `None` when no floor set meets the target at both ends of the tier range.

    A floor set meets the target when its `key` measure is at most `target` at both ends. The rows of the two ends are
    matched by family and level. Among the floor sets that meet the target, the proposal is the one with the smallest
    total floor that also serves every market's flow at both ends. A set serves the flow when its worst market
    refuses at most `refusal` of that market's directional notional over the 90 days.

    Each floor dollar is exposure that the house may carry without backing at zero NAV, so the smallest total is
    taken. When no set that meets the target also serves the flow, the proposal is the set whose worst market
    refuses the least. Equal totals are broken by the worst market's refusal, and then by the family and level."""
    by_end = {tier: {(r["family"], r["level"]): r for r in rows} for tier, rows in joints.items()}
    common = set.intersection(*(set(rows) for rows in by_end.values()))
    meeting = [k for k in common if all(by_end[t][k][key] <= target for t in by_end)]
    if not meeting:
        return None
    worst = {k: max(worst_market_refusal(by_end[t][k]) for t in by_end) for k in meeting}
    total = {k: by_end[BRACKET[0]][k]["total_floor"] for k in meeting}
    serving = [k for k in meeting if worst[k] <= refusal]
    best = min(serving, key=lambda k: (total[k], worst[k], k)) if serving else min(meeting, key=lambda k: (worst[k], total[k], k))
    return {"family": best[0], "level": best[1], "serves_flow": bool(serving), "worst_market_refusal": worst[best],
            "rows": {t: by_end[t][best] for t in by_end}}


def market_floors(row: dict, symbols: list[str]) -> np.ndarray:
    """Returns the market floors in `row` as an array in the order of `symbols`. The row holds them as a dictionary or as its JSON text."""
    floors = row["market_floors"]
    floors = json.loads(floors) if isinstance(floors, str) else floors
    return np.array([floors[s] for s in symbols])


def total_sweep(scenario, markets, bars, flow, floors: np.ndarray, workers: int) -> list[dict]:
    """Runs the proposed market floors with a total floor at each fraction in `experiments.TOTAL_FRACTIONS` of their sum.

    Every total floor runs on the same paths. The function returns one row for each fraction."""
    from model import experiments, simulate

    lanes = np.repeat(floors[None, :], len(experiments.TOTAL_FRACTIONS), axis=0)
    totals = experiments.TOTAL_FRACTIONS * floors.sum()
    (out,) = simulate.run_many([(replace(scenario, name=f"{scenario.name} total"), markets, bars, flow, lanes, totals)], workers)
    return experiments.joint_rows(markets, out, lanes, totals, experiments.TOTAL_FRACTIONS.tolist())


def write_rows(path, rows: list[dict]) -> None:
    """Writes `rows` to a CSV file at `path`, and creates its directory when needed. A value that is a dictionary is written as JSON text."""
    path.parent.mkdir(parents=True, exist_ok=True)
    flat = [{k: (json.dumps(v) if isinstance(v, dict) else v) for k, v in r.items()} for r in rows]
    keys = list(dict.fromkeys(k for r in flat for k in r))
    with open(path, "w", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=keys)
        writer.writeheader()
        writer.writerows(flat)


def per_market(scenario, markets, bars, flow, workers: int) -> list[dict]:
    """Runs each market alone at its own share of the flow and its own spread bands, and returns one row for each market and floor.

    The floors are the cap study's floor grid (`experiments.MARKET_FLOORS`), and there is no total cap
    (`experiments.per_market` also runs each market alone)."""
    from model import experiments, simulate

    floors = experiments.MARKET_FLOORS[:, None]
    total = np.full(len(experiments.MARKET_FLOORS), experiments.NO_TOTAL_LIMIT)
    tasks = [(replace(scenario, spread_bands=(scenario.spread_bands[i],)), markets.subset([i]), bars, flow, floors, total)
             for i in range(len(markets.symbols))]
    rows = []
    for symbol, out in zip(markets.symbols, simulate.run_many(tasks, workers)):
        for lane, floor in enumerate(experiments.MARKET_FLOORS):
            rows.append({"symbol": symbol, "floor": float(floor), **experiments.lane_stats(out, lane)})
    return rows


def income(scenario, markets, bars, flow, paths: int, grid: np.ndarray, workers: int) -> list[dict]:
    """Runs the retained-NAV simulation (`model/retained.py`, its baseline case) on the launch markets.

    The house starts each run with one grid floor as its capital. Every hour, it sweeps out everything above that
    capital. It trades under the genesis's caps as shares of NAV, with no dollar floors. The function returns one row
    for each floor, with the amount that the house distributed."""
    from model import retained, simulate

    n = len(markets.symbols)
    run = replace(scenario, name=f"{scenario.name} income", paths=paths, batch_paths=retained.batch_paths(n), sweep_epoch_h=1)
    floors, total = np.zeros((len(grid), n)), np.zeros(len(grid))
    (out,) = simulate.run_many([(run, replace(markets, shared=np.ones(n)), bars, flow, floors, total, grid)], workers)
    return retained.lane_rows(out, "baseline", n, grid)


SENSITIVITIES = {  # Each name maps to the scenario changes that it makes. The "target flow" case changes the flow instead (`calib.target`).
    "baseline": {}, "target flow": {}, "flow x0.25": {"flow_scale": 0.25}, "no farming": {"hedged_scale": 0.0},
    "vol x2": {"vol_scale": 2.0}, "one client direction": {"common_direction": True},
}
SENSITIVITY_SCALES = (0.3, 1.0)  # The factors by which the sensitivity runs scale the proposed floors.


def sensitivity(scenario, markets, bars, flow, target_flow, floors: np.ndarray, workers: int) -> list[dict]:
    """Runs the proposed floors, and the same floors scaled by each factor in `SENSITIVITY_SCALES`, under each case in `SENSITIVITIES`.

    Every case runs on the same paths. The function returns one row for each case and scale."""
    from model import experiments, simulate

    lanes = np.array(SENSITIVITY_SCALES)[:, None] * floors[None, :]
    tasks = [(replace(scenario, name=name, **change), markets, bars, target_flow if name == "target flow" else flow, lanes, lanes.sum(axis=1))
             for name, change in SENSITIVITIES.items()]
    rows = []
    for name, out in zip(SENSITIVITIES, simulate.run_many(tasks, workers)):
        for lane, scale in enumerate(SENSITIVITY_SCALES):
            rows.append({"scenario": name, "floor_scale": scale, **experiments.lane_stats(out, lane)})
    return rows

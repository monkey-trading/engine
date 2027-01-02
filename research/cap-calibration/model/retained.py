"""Finds the retained house NAV for each number of markets.

The retained NAV is the staking liquidity floor. An epoch close distributes the NAV and cash above that floor.
Once the house has earned the floor, the floor is therefore the NAV that the house keeps.

The study holds the house at that floor, which is the worst case for solvency. Each 90-day run opens with the
floor as capital and sweeps everything above the floor at every `sweep_epoch_h`, so fees never build a cushion. The
exposure caps are the genesis NAV shares (`house_cap_bps` and `house_total_cap_bps`), with no dollar floors. The
floor is therefore also the NAV that the caps are a share of. Markets beyond the genesis's launch set are clones
(`expansion.py`).

For each market count and variant, the floor rises along a geometric grid on the same paths. The retained NAV is the
lowest grid floor that meets two conditions, both at that floor and at every higher grid floor:

- The floor serves the flow. It rejects at most `REFUSAL_LIMIT` of the directional notional. A floor that rejects
  more is excluded because the caps would throttle the house into looking safe.
- House cash is below zero in at most `TARGET` of the paths.
"""

import csv
from dataclasses import replace

import numpy as np

from model import experiments, simulate
from catalogue import PLANNED_CRYPTO_TIERS, PREVIOUS_CRYPTO_TIERS, load_genesis
from model.flow import with_schedule
from model.expansion import expand, require_profiles, with_crypto_bands

# The largest share of paths in which house cash may be below zero.
TARGET = 0.01
# The largest share of directional notional that a floor may reject and still serve the flow.
REFUSAL_LIMIT = 0.01
MARKET_COUNTS = (37, 50, 75, 100, 150, 200, 300, 500)
# The ratio between consecutive floors of the grid, and the grid's lowest and highest floors in USD.
GRID_RATIO = 1.6
GRID_LOW, GRID_HIGH = 4e6, 3e9
# The baseline's clones all copy equity markets, and they share 70% of their returns with their template.
BASE_CLASS_WEIGHTS = {"equity": 1.0}
BASE_SHARED = 0.7

CRYPTO_BANDS = {"planned": PLANNED_CRYPTO_TIERS, "previous": PREVIOUS_CRYPTO_TIERS, "genesis": None}
PREVIOUS = "crypto bands 1% to $1M, 20% above"
GENESIS = "crypto margin 10% (genesis)"
# The dollar-cap variants replace the NAV shares with fixed dollar caps. Each market is capped at the named number of
# dollars of net client exposure, and the total cap is their sum, whatever the NAV. With NAV shares, the loss that a
# gap can cause scales with the NAV. Only dollar caps make the NAV a cushion whose size can be chosen.
DOLLAR_1M = "dollar caps $1M a market"
DOLLAR_10M = "dollar caps $10M a market"
DOLLAR_GRID = np.array([0.0, 5e5, 1e6, 2e6, 4e6, 8e6, 16e6, 32e6, 64e6])
DOLLAR_PATHS = {DOLLAR_10M: {37: 2000, 100: 1000, 500: 300}, DOLLAR_1M: {37: 1000, 500: 150}}

# Each entry maps a variant's name to its scenario changes and its expansion changes. The baseline uses the planned
# bands on BTC-USD and ETH-USD (`catalogue.PLANNED_CRYPTO_TIERS`). Its clones are equity markets that are correlated
# 0.7 with their template, and each clone is as busy as its template. The baseline sweeps every hour.
VARIANTS = {
    "baseline": ({}, {}),
    PREVIOUS: ({}, {"crypto_bands": "previous"}),
    GENESIS: ({}, {"crypto_bands": "genesis"}),
    "no farming": ({"hedged_scale": 0.0}, {}),
    "farming x2": ({"hedged_scale": 2.0}, {}),
    "vol x1.5": ({"vol_scale": 1.5}, {}),
    "vol x2": ({"vol_scale": 2.0}, {}),
    "correlation 0.3": ({}, {"shared": 0.3}),
    "correlation 0.9": ({}, {"shared": 0.9}),
    "correlation 1": ({}, {"shared": 1.0}),
    "one client direction": ({"common_direction": True}, {}),
    "flow x0.25": ({}, {"flow_scale": 0.25}),
    "flow x4": ({}, {"flow_scale": 4.0}),
    "total flow fixed": ({}, {"flow_mode": "fixed_total"}),
    "tail flow": ({}, {"flow_mode": "tail"}),
    "sweep daily": ({"sweep_epoch_h": 24}, {}),
    "sweep weekly": ({"sweep_epoch_h": 168}, {}),
    "no sweep": ({"sweep_epoch_h": 0}, {}),
    DOLLAR_1M: ({}, {"dollar_cap": 1e6}),
    DOLLAR_10M: ({}, {"dollar_cap": 1e7}),
    "crypto clones": ({}, {"class_weights": {"crypto": 1.0}}),
    "index and commodity clones": ({}, {"class_weights": {"index": 1.0, "commodity": 1.0}}),
    "mixed clones": ({}, {"class_weights": {"equity": 6.0, "fx": 2.0, "index": 1.0, "commodity": 1.0, "crypto": 1.0}}),
}


def floor_grid(lo: float, hi: float) -> np.ndarray:
    """Returns the geometric grid of floors that starts at `lo` and ends at the first value at or above `hi`."""
    return lo * GRID_RATIO ** np.arange(int(np.ceil(np.log(hi / lo) / np.log(GRID_RATIO))) + 1)


# Each table below maps a market count to a number of paths. The headline is the baseline at every count. The other
# groups run the sensitivities at the launch count, at a middle count and at the largest count.
HEADLINE_PATHS = {37: 4000, 50: 1500, 75: 1000, 100: 1000, 150: 500, 200: 400, 300: 300, 500: 200}
# The paths of the two variants that change the crypto margin bands, `PREVIOUS` and `GENESIS`.
COMPARISON_PATHS = {37: 500, 50: 400, 75: 300, 100: 300, 150: 150, 200: 150, 300: 100, 500: 60}
SENSITIVITY_PATHS = {37: 300, 100: 150}
# These variants give answers that change with the market count, so `plan` runs them at several counts, on fewer paths.
SCALING_VARIANTS = ("no farming", "vol x2", "correlation 1", "flow x4", "crypto clones", "mixed clones")
SCALING_PATHS = {37: 100, 100: 100, 200: 100, 500: 60}
# The numbers of paths, taken from the start of the 37-market baseline, at which the stage also records results.
STABILITY_PATHS = (500, 1000, 2000, 4000)


def batch_paths(n: int) -> int:
    """Returns the number of paths in a batch, which falls as the market count `n` grows, to limit memory use.

    The batch size is part of the random stream, so a different size gives different paths.
    """
    return int(max(5, min(25, 2500 // n)))


def plan() -> list[tuple[str, int, int]]:
    """Returns the (variant, market count, paths) of every run in the stage, in run order."""
    runs = [("baseline", n, paths) for n, paths in HEADLINE_PATHS.items()]
    runs += [(v, n, paths) for v in (PREVIOUS, GENESIS) for n, paths in COMPARISON_PATHS.items()]
    runs += [(v, n, paths) for v, counts in DOLLAR_PATHS.items() for n, paths in counts.items()]
    for n, paths in SENSITIVITY_PATHS.items():
        runs += [(v, n, paths) for v in VARIANTS if v not in ("baseline", PREVIOUS, GENESIS, *DOLLAR_PATHS)]
    runs += [(v, n, paths) for v in SCALING_VARIANTS for n, paths in SCALING_PATHS.items()]
    first = {}
    for v, n, paths in runs:
        first.setdefault((v, n), paths)  # A run that is in two groups takes the paths of the first group.
    return [(v, n, paths) for (v, n), paths in first.items()]


def take(out: dict, k: int) -> dict:
    """Returns the first `k` paths of a run's outputs, and leaves the scalar `identity_gap` and other non-array entries as they are."""
    return {key: (v[:k] if getattr(v, "ndim", 0) >= 1 and key != "identity_gap" else v) for key, v in out.items()}


def run_variant(scenario, markets, bars, flow, classes, listed, n: int, variant: str, paths: int, grid: np.ndarray, workers: int, slices: tuple = ()) -> list[dict]:
    """Runs one market count `n` under one variant and returns a row for each grid floor.

    When `slices` is not empty, the function returns rows for each path count in `slices` instead of for the full
    number of paths. Each set of rows is computed from the first that many paths.
    """
    changes, expansion = VARIANTS[variant]
    scenario = replace(scenario, name=f"{variant} {n}", paths=paths, batch_paths=batch_paths(n), **({"sweep_epoch_h": 1} | changes))
    spec = {"class_weights": BASE_CLASS_WEIGHTS, "shared": BASE_SHARED, "crypto_bands": "planned"} | expansion
    tiers = CRYPTO_BANDS[spec.pop("crypto_bands")]
    if tiers is not None:
        genesis = load_genesis()["markets"]
        markets = with_crypto_bands(markets, tiers)
        source = next(m["margin_tiers"] for m in genesis if m["margin_tiers"][0]["bps"] == tiers[0]["bps"])
        flow = with_schedule(flow, source, tiers)
    require_profiles(markets, flow)
    dollar = spec.pop("dollar_cap", None)
    m, b = expand(markets, bars, classes, listed, n, **spec)
    floors, total = np.zeros((len(grid), n)), np.zeros(len(grid))
    if dollar is not None:
        m = replace(m, cap_bps=np.zeros(n, dtype=int), total_cap_bps=0)
        floors, total = np.full((len(grid), n), dollar), np.full(len(grid), dollar * n)
    (out,) = simulate.run_many([(scenario, m, b, flow, floors, total, grid)], workers)
    return [row for count in slices or (scenario.paths,) for row in lane_rows(take(out, count), variant, n, grid)]


STAT_KEYS = ("paths", "p_short", "short_paths", "p_short_upper", "p_ever", "refused_share_directional", "refused_share_week1", "fee_mean", "bad_debt_mean", "bad_debt_p99", "nav_end_mean")


def lane_rows(out: dict, variant: str, n: int, grid: np.ndarray) -> list[dict]:
    """Returns a row for each grid floor.

    A row holds the lane's measures (`STAT_KEYS`), the mean amount that the sweeps distributed, the first percentile
    of the lowest house cash, and the mean spread income. It also holds the mean filled notional and the mean churn
    fees, when the run records them.
    """
    rows = []
    for lane, capital in enumerate(grid):
        stats = experiments.lane_stats(out, lane)
        lowest = np.where(np.isfinite(out["min_cash"][:, lane]), out["min_cash"][:, lane], 0.0)
        rows.append(
            {"variant": variant, "markets": n, "floor": float(capital)}
            | {key: stats[key] for key in STAT_KEYS}
            | {"distributed_mean": float(out["distributed"][:, lane].mean()), "min_cash_p01": float(np.quantile(lowest, 0.01)),
               "spread_income_mean": (float(out["spread_income"][:, lane].mean()) if "spread_income" in out else 0.0)}
            | {f"{k}_mean": float(out[k][:, lane].mean()) for k in ("filled", "churn_fee", "churn_fee_central", "churn_fee_gross") if k in out}
        )
    return rows


def workers_for(n: int, workers: int) -> int:
    """Returns the number of worker processes to use, which falls as the market count `n` grows, to limit memory use."""
    return max(1, min(workers, 3 if n <= 150 else 2))


def run_stage(scenario, markets, bars, flow, classes, listed, workers: int, rows_path, stability_path, only=None, log=print) -> None:
    """Runs every run in `plan()` and appends each run's rows to `rows_path` as the run finishes.

    The function skips a run whose variant and market count are already in `rows_path`, so an interrupted stage
    resumes where it stopped. The 37-market baseline also writes its rows for each count in `STABILITY_PATHS` to
    `stability_path`. When `only` is given, the stage runs only those variants.
    """
    grid = floor_grid(GRID_LOW, GRID_HIGH)
    done = {(r["variant"], int(r["markets"])) for r in read_rows(rows_path)} if rows_path.exists() else set()
    for variant, n, paths in plan():
        if (variant, n) in done or (only and variant not in only):
            continue
        slices = STABILITY_PATHS if (variant, n) == ("baseline", 37) else ()
        rows = run_variant(scenario, markets, bars, flow, classes, listed, n, variant, paths, DOLLAR_GRID if variant in DOLLAR_PATHS else grid, workers_for(n, workers), slices)
        full = [r for r in rows if r["paths"] == paths]
        append_rows(rows_path, full)
        if slices:
            append_rows(stability_path, [r for r in rows if r["paths"] in slices])
        log(f"{variant} {n} markets, {paths} paths done")


def append_rows(path, rows: list[dict]) -> None:
    new = not path.exists()
    with open(path, "a", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=list(rows[0]))
        if new:
            writer.writeheader()
        writer.writerows(rows)


def retained_nav(rows: list[dict], target: float = TARGET, refusal: float | None = REFUSAL_LIMIT) -> dict:
    """Returns the retained NAV of one variant and market count, from that run's rows.

    The retained NAV is the lowest floor that meets two conditions, both at that floor and at every higher grid
    floor. The floor serves the flow, and it keeps house cash below zero in at most `target` of the paths. A floor
    serves the flow when it rejects at most `refusal` of the directional notional. With `refusal` set to None, every
    floor serves the flow.

    The result has the serve floor, the safe floor, the retained NAV and the row at the retained NAV. A value is
    None when even the top of the grid does not meet its condition.
    """
    rows = sorted(rows, key=lambda r: r["floor"])
    serve = 0.0 if refusal is None else next((r["floor"] for i, r in enumerate(rows) if all(x["refused_share_directional"] <= refusal for x in rows[i:])), None)
    safe = next((r["floor"] for i, r in enumerate(rows) if all(x["p_short"] <= target for x in rows[i:])), None)
    both = None if serve is None or safe is None else max(serve, safe)
    at = next((r for r in rows if r["floor"] == both), None)
    return {"serve_floor": serve, "safe_floor": safe, "retained_nav": both, "row": at}


def standard_error(p: float, n: int) -> float:
    """Returns the binomial standard error of a share `p` that is measured over `n` paths."""
    return float(np.sqrt(max(p * (1 - p), 0.0) / n))


def read_rows(path) -> list[dict]:
    with open(path) as fh:
        rows = list(csv.DictReader(fh))
    for row in rows:
        for k, v in row.items():
            try:
                row[k] = float(v)
            except ValueError:
                pass
    return rows

"""Entry point for the cap calibration: fetch, derive, simulate, and report.

Run with `python -I run.py <command>` from any directory; every path is relative to this file.
`all` runs every simulation stage and the report from the committed derived data. Each stage's
paths and batch size default to those of the committed results; the batch size is part of the
random stream, so a different one gives different (equally valid) paths.
"""

import argparse
import hashlib
import json
import sys
import time
from dataclasses import asdict, replace
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

RAW = ROOT / "data" / "raw"
DERIVED = ROOT / "data" / "derived"
RESULTS = ROOT / "results"
STAGES = ("per-market", "joint", "sensitivity")
# Each stage's default number of paths and paths per batch. The `retained` entry is a placeholder, because
# that stage sets the paths and batch size of each run itself (`model/retained.py`).
DEFAULTS = {"per-market": (2000, 500), "joint": (2000, 25), "sensitivity": (1000, 25), "stress": (2000, 25), "retained": (1, 1)}
# The number of benign trials, for each market and threshold, that measure the toxicity false-positive rate.
TOXICITY_MC_TRIALS = 40_000
# The target share of paths. The total-floor sweep and the sensitivities start from the floors chosen for it.
BASE_TARGET = 0.01
# The measure whose choice at `BASE_TARGET` is the starting point of the sensitivities.
SENSITIVITY_MEASURE = "p_short"


def inputs():
    import numpy as np

    from catalogue import load_genesis
    from model import prices, simulate
    from model.expansion import require_profiles
    from model.flow import load, load_mix, with_genesis_profiles

    bars, symbols = prices.load_bars(DERIVED / "hourly_bars.npz")
    genesis = load_genesis()
    # The derived bars cover every market the study has priced. The genesis does not list DE40, UK100
    # or BRENT, so the study keeps only the markets that the genesis lists.
    listed = {m["symbol"] for m in genesis["markets"]}
    missing = sorted(listed - set(symbols))
    if missing:
        raise ValueError(f"no hourly bars for genesis markets {missing}: re-run derive-markets")
    keep = [i for i, symbol in enumerate(symbols) if symbol in listed]
    bars, symbols = bars[:, keep], [symbols[i] for i in keep]
    flow = with_genesis_profiles(load(DERIVED), [m for m in genesis["markets"] if m["symbol"] in symbols])
    benchmarks = {r["benchmark"]: float(r["bps"]) for r in read_rows(DERIVED / "benchmarks.csv")}
    markets = simulate.load_markets(genesis, symbols, load_mix(DERIVED, symbols), bars, benchmarks)
    require_profiles(markets, flow)
    return np, simulate, bars, flow, markets


def manifest(args, scenario) -> dict:
    hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()[:16] for p in sorted(DERIVED.iterdir()) if p.is_file()}
    record = {"command": sys.argv[1:], "derived_sha256": hashes, "workers": getattr(args, "workers", None)}
    if scenario is not None:
        record["scenario"] = asdict(scenario)
    return record


def read_rows(path: Path) -> list[dict]:
    import csv

    with path.open() as fh:
        rows = list(csv.DictReader(fh))
    for row in rows:
        for k, v in row.items():
            try:
                row[k] = float(v)
            except ValueError:
                pass
    return rows


def simulate_stage(stage: str, args) -> None:
    from model import experiments

    np, simulate, bars, flow, markets = inputs()
    paths, batch_paths = DEFAULTS[stage]
    scenario = simulate.Scenario(seed=args.seed, paths=args.paths or paths, batch_paths=args.batch_paths or batch_paths)
    RESULTS.mkdir(exist_ok=True)
    started = time.time()
    if stage == "per-market":
        rows = experiments.per_market(scenario, markets, bars, flow, args.workers)
        experiments.write_rows(RESULTS / "per_market_sweep.csv", rows)
    elif stage == "retained":
        extras = retained_stage(np, scenario, markets, bars, flow, args)
    elif stage == "stress":
        extras = stress_stage(experiments, np, scenario, markets, bars, flow, args)
    elif stage == "joint":
        sweep = read_rows(RESULTS / "per_market_sweep.csv")
        families = experiments.joint(scenario, markets, bars, flow, sweep, args.workers)
        for family, rows in families.items():
            experiments.write_rows(RESULTS / f"joint_{family}.csv", rows)
        base_rows = {}
        for key in experiments.MEASURES:
            options = experiments.candidates(families, key)
            base_rows[key] = experiments.chosen(options, key, BASE_TARGET) or min(options, key=lambda r: r["total_floor"])
        for key, rows in experiments.total_sweep(scenario, markets, bars, flow, base_rows, args.workers).items():
            for row in rows:
                row["base_family"] = base_rows[key]["family"]
                row["base_level"] = base_rows[key]["level"]
            experiments.write_rows(RESULTS / f"joint_total_{key}.csv", rows)
    elif stage == "sensitivity":
        families = {f: read_rows(RESULTS / f"joint_{f}.csv") for f in (SENSITIVITY_MEASURE, "uniform")}
        options = experiments.candidates(families, SENSITIVITY_MEASURE)
        chosen = experiments.chosen(options, SENSITIVITY_MEASURE, BASE_TARGET)
        met = chosen is not None
        chosen = chosen or min(options, key=lambda r: r["total_floor"])
        floors = experiments.market_floors(chosen, markets.symbols)
        out = experiments.sensitivity(scenario, markets, bars, flow, floors, args.workers)
        for row in out:
            row["base_family"] = chosen["family"]
            row["base_level"] = chosen["level"]
            row["base_meets_target"] = met
            row["base_measure"] = SENSITIVITY_MEASURE
        experiments.write_rows(RESULTS / "sensitivity.csv", out)
    record = manifest(args, scenario) | {"seconds": round(time.time() - started)}
    if stage == "retained":
        record |= extras
    if stage == "stress":
        record |= extras
        record["scenario"] = asdict(replace(scenario, name="utilisation", utilisation_stats=True))
    (RESULTS / f"manifest_{stage}.json").write_text(json.dumps(record, indent=1, default=str))


def retained_stage(np, scenario, markets, bars, flow, args) -> dict:
    """Runs the retained-NAV study (`model/retained.py`): the baseline at every market count, and the sensitivities.

    Each run appends its rows to `results/retained_nav.csv`. Deleting that file starts the study over.
    `model/retained.py` sets the paths and batch size of each run, so `--paths` does not change them.
    Returns the manifest entries that record the plan, the floor grid and the class weights.
    """
    import csv

    from model import expansion, retained

    classes = expansion.asset_classes(DERIVED)
    with (DERIVED / "market_mix.csv").open() as fh:
        listed = {r["symbol"] for r in csv.DictReader(fh) if r["listed"] == "True"}
    retained.run_stage(scenario, markets, bars, flow, classes, listed, args.workers, RESULTS / "retained_nav.csv", RESULTS / "retained_stability.csv", only=args.only, log=lambda m: print(m, flush=True))
    return {"plan": [list(p) for p in retained.plan()], "grid": retained.floor_grid(retained.GRID_LOW, retained.GRID_HIGH).tolist(), "class_weights": retained.BASE_CLASS_WEIGHTS, "shared": retained.BASE_SHARED}


def stress_stage(experiments, np, scenario, markets, bars, flow, args) -> dict:
    """Runs the stress-trigger calibration and returns the manifest entries that record its settings.

    The move thresholds come from minute-scale simulations of each market's trading hours. The divergence
    shares come from the stale-fill cost model. The utilisation levels come from the Monte Carlo's hourly
    books at three families of floors. The stage writes the three tables and the choice to `results/`.
    """
    import json

    from catalogue import load_genesis
    from model import stress

    genesis = load_genesis()
    params = genesis["params"]
    cooldown_s = params["stress_cooldown_ms"] // 1000
    window_s = params["stress_move_window_ms"] // 1000
    mix = {s: float(w) for s, w in zip(markets.symbols, markets.mix)}
    move_rows = stress.move_tables(bars, markets.symbols, markets.mix, hours_per_market=args.move_hours, seed=scenario.seed, cooldown_s=cooldown_s)
    experiments.write_rows(RESULTS / "stress_moves.csv", move_rows)
    move_choice = stress.choose_move(move_rows, window_s=window_s)

    div_choice = stress.choose_divergence(genesis)
    div_rows = stress.divergence_tables(genesis, calibrated=div_choice)
    experiments.write_rows(RESULTS / "stress_divergence.csv", div_rows)

    floors_by_family = {
        "uniform_1M": np.full(len(markets.symbols), 1e6),
        "uniform_10M": np.full(len(markets.symbols), 1e7),
        "house_cash_1pct": stress_house_cash_floors(markets.symbols),
    }
    gaps = stress.gap_tables(bars, markets.symbols)
    util_rows = stress.utilisation(scenario, markets, bars, flow, floors_by_family, gaps, args.workers)
    experiments.write_rows(RESULTS / "stress_utilisation.csv", util_rows)
    util_choice = stress.choose_utilisation(util_rows, mix)
    house_cash = floors_by_family["house_cash_1pct"]
    floors_source = hashlib.sha256((RESULTS / "joint_p_short.csv").read_bytes()).hexdigest()[:16]
    floors_inputs = hashlib.sha256(np.ascontiguousarray(house_cash).data).hexdigest()[:16]

    choice = {
        "stress_move_window_ms": move_choice["window_s"] * 1000,
        "move_bps_l1": move_choice["move_bps_l1"],
        "move_bps_l2": move_choice["move_bps_l2"],
        "divergence_share_bps_l1": div_choice["divergence_share_l1"],
        "divergence_share_bps_l2": div_choice["divergence_share_l2"],
        "utilisation_bps_l1": util_choice["utilisation_bps_l1"],
        "utilisation_bps_l2": util_choice["utilisation_bps_l2"],
        "method": {
            "move": {k: v for k, v in move_choice.items()},
            "divergence": {k: v for k, v in div_choice.items()},
            "utilisation": {k: v for k, v in util_choice.items()},
        },
    }
    (RESULTS / "stress_choice.json").write_text(json.dumps(choice, indent=1))
    return {
        "move_hours": args.move_hours,
        "utilisation_stats": True,
        "stress_move_window_ms": window_s * 1000,
        "stress_cooldown_ms": cooldown_s * 1000,
        "floor_families": {name: ("uniform" if name.startswith("uniform") else "per-market") for name in floors_by_family},
        # The house-cash family comes from the committed joint run. The hash records that run's file and
        # the floors used, so a rerun of the joint stage shows up as a different hash.
        "house_cash_floors_sha256": f"floors:{floors_inputs},source:{floors_source}",
    }


def stress_house_cash_floors(symbols: list[str]) -> "np.ndarray":
    """Returns the per-market floors of the house-cash 1% family, in the order of `symbols`.

    The floors come from the row of `results/joint_p_short.csv` whose family is `p_short` and whose level
    is 1.0. Raises `ValueError` when that file has no such row.
    """
    import json

    import numpy as np

    for row in read_rows(RESULTS / "joint_p_short.csv"):
        if row["family"] == "p_short" and row["level"] == 1.0:
            floors = json.loads(row["market_floors"]) if isinstance(row["market_floors"], str) else row["market_floors"]
            return np.array([floors[s] for s in symbols])
    raise ValueError("committed joint_p_short.csv has no binding row for the house-cash family")


def toxicity_stage(experiments, markets, bars, flow, args) -> dict:
    """Runs the toxicity calibration and returns the manifest entries that record its settings.

    The stage takes each market's fill-size quantiles from the observed size distribution. It takes the
    markout scales from the bars' Parkinson volatility. It then chooses the memory, the prior, the tier
    thresholds and the spreads, using the drift, the climb and the benign false-positive limits. The stage
    writes the table and the choice to `results/`.
    """
    import json

    from catalogue import load_genesis
    from model import toxicity

    genesis = load_genesis()
    symbols = list(markets.symbols)
    sigma = toxicity.sigma_markout_bps(bars)
    sizes = toxicity.size_quantiles(flow.sizes, genesis)
    toxicity.require_coverage(symbols, sizes, genesis)
    rows = []
    for m, symbol in enumerate(symbols):
        if symbol not in sizes:
            continue
        rows.append(
            {
                "symbol": symbol,
                "sigma_markout_bps": round(float(sigma[m]), 4),
                **{k: round(v, 0) for k, v in sizes[symbol].items()},
            }
        )
    memory_choice = toxicity.choose_memory(sigma, symbols, sizes)
    prior_choice = toxicity.choose_prior(memory_choice["memory_usd"], sizes, symbols)
    tier_choice = toxicity.choose_tiers(sigma, symbols, sizes, memory_choice["memory_usd"], prior_choice["prior_usd"], args.seed, TOXICITY_MC_TRIALS)
    # Add each market's drift at the chosen memory to its row of the table.
    for row in rows:
        m = symbols.index(row["symbol"])
        for q in ("n50", "n99"):
            row[f"drift_{q}_bps"] = round(toxicity.drift_bound_sigma(sigma[m], row[q], memory_choice["memory_usd"]), 4)
    experiments.write_rows(RESULTS / "toxicity_markets.csv", rows)
    choice = {
        "toxicity": {
            "horizon_ms": toxicity.HORIZON_MS,
            "prior_usd": prior_choice["prior_usd"],
            "memory_usd": memory_choice["memory_usd"],
            "tiers": [
                {"min_score_bps": tier_choice["tier1_bps"], "extra_spread_bps": tier_choice["spread1_bps"]},
                {"min_score_bps": tier_choice["tier2_bps"], "extra_spread_bps": tier_choice["spread2_bps"]},
            ],
        },
        "method": {"memory": memory_choice, "prior": prior_choice, "tiers": tier_choice},
    }
    (RESULTS / "toxicity_choice.json").write_text(json.dumps(choice, indent=1))
    return {"toxicity_mc_trials": TOXICITY_MC_TRIALS, "toxicity_seed": args.seed}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pt = sub.add_parser("fetch-papertrade", help="pull papertrade.xyz Exchange logs from HyperEVM")
    pt.add_argument("--to-block", type=int, help="last block; defaults to the manifest's, else the latest")
    sub.add_parser("fetch-markets", help="pull public price history and volume for the launch markets")
    sub.add_parser("derive-papertrade", help="decode papertrade positions into the behaviour dataset")
    sub.add_parser("derive-markets", help="build the hourly price dataset, market statistics, and mix")
    tx = sub.add_parser("toxicity", help="calibrate the toxicity parameters (prior, memory, tiers); writes results/toxicity_*")
    tx.add_argument("--seed", type=int, default=1)
    for name in (*STAGES, "stress", "retained", "all"):
        sim = sub.add_parser(name, help=f"run the {name} stage" if name != "all" else "run every stage and the report")
        sim.add_argument("--workers", type=int, default=4)
        sim.add_argument("--paths", type=int, help="paths per run; defaults per stage (DEFAULTS)")
        sim.add_argument("--seed", type=int, default=1)
        sim.add_argument("--batch-paths", type=int, help="paths per worker job, part of the random stream; defaults per stage (DEFAULTS)")
        if name == "retained":
            sim.add_argument("--only", nargs="*", help="run only these variants of the plan")
        if name == "stress":
            sim.add_argument("--move-hours", type=int, default=400, help="history hours per market for the move-trigger tables")
    sub.add_parser("report", help="write results/report.md from the stage outputs")
    args = parser.parse_args()

    if args.command == "fetch-papertrade":
        from fetch import papertrade

        papertrade.fetch(RAW / "papertrade", args.to_block)
    elif args.command == "fetch-markets":
        from fetch import markets

        markets.fetch(RAW / "markets")
    elif args.command == "derive-papertrade":
        from derive import papertrade

        papertrade.derive(RAW / "papertrade", RAW / "markets", DERIVED)
    elif args.command == "derive-markets":
        from derive import markets

        markets.derive(RAW / "markets", DERIVED)
    elif args.command in (*STAGES, "stress", "retained"):
        simulate_stage(args.command, args)
    elif args.command == "toxicity":
        class ToxArgs:
            pass

        tox_args = ToxArgs()
        tox_args.seed = args.seed
        from model import experiments as experiments_mod

        np_, sim, bars, flow, markets = inputs()
        started = time.time()
        extras = toxicity_stage(experiments_mod, markets, bars, flow, tox_args)
        record = {
            "command": sys.argv[1:],
            # The record has no scenario, because the calibration uses exact recurrences and benign trials
            # rather than simulated paths.
            "derived_sha256": manifest(args, None)["derived_sha256"],
            "seconds": round(time.time() - started),
        } | extras
        (RESULTS / "manifest_toxicity.json").write_text(json.dumps(record, indent=1, default=str))
    elif args.command == "all":
        for stage in STAGES:
            simulate_stage(stage, args)
        from model import report

        report.write(DERIVED, RESULTS)
    elif args.command == "report":
        from model import report

        report.write(DERIVED, RESULTS)


if __name__ == "__main__":
    main()

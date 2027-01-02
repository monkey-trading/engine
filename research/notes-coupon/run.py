"""The senior notes' coupon rate, tier boosts and cut notice (#1435).

Usage (from a virtualenv with requirements.txt, in this directory):
    python -I run.py sim [--only NAME ...]   the house simulation runs `plan()` lists, saved in data/
    python -I run.py tranche                 the notes through the house's days at each coupon: results/tranche.json
    python -I run.py income                  what the notes' capital adds to the house's income: results/income.json
    python -I run.py boost                   the farming cost of each tier and the boosts it admits: results/boost.json
    python -I run.py notice                  the cut notice's windows and the recovery times: results/notice.json
    python -I run.py report                  results/report.md and results/proposal.toml

`sim` is the long stage (the cap study's hourly model, about two hours of three workers); the others
read data/ and the committed results and take seconds. Every stage is deterministic.
"""

import argparse
import hashlib
import json
import sys
import time
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from coupon.common import RESULTS, liquidity_floor, redemption_notice_days  # noqa: E402

COVERAGE = (0, 1, 3, 5)  # The values of k, as multiples of the junior equity. A lane's gross capital is the floor times one plus k.
SENSITIVITY_COVERAGE = (0, 3)


@dataclass(frozen=True)
class Run:
    kind: str  # Either "unswept" or "swept".
    tier: int
    flow: str
    variant: str
    paths: int
    coverage: tuple

    @property
    def name(self) -> str:
        return f"{self.kind}_t{self.tier}_{self.flow}_{self.variant.replace(' ', '_')}"


def plan() -> list[Run]:
    """Every run, in the order `sim` takes them."""
    runs = [Run("unswept", t, f, "baseline", 500, (0, 3, 5)) for t in (0, 3) for f in ("current", "target")]
    runs += [Run("unswept", t, "target", v, 200, SENSITIVITY_COVERAGE)
             for v in ("flow x0.25", "no farming", "vol x2", "one client direction") for t in (0, 3)]
    runs += [Run("swept", t, f, "baseline", 200, COVERAGE) for t in (0, 3) for f in ("current", "target")]
    runs += [Run("swept", t, f, "flow x4", 150, COVERAGE) for t in (0, 3) for f in ("current", "target")]
    runs += [Run("swept", t, "target", "flow x10", 150, COVERAGE) for t in (0, 3)]
    return runs


def stage_sim(args):
    from coupon import sim

    floor = liquidity_floor()
    for run in plan():
        if args.only and not any(run.name.startswith(o) for o in args.only):
            continue
        if (sim.DATA / f"{run.name}.npz").exists() and not args.force:
            continue
        started = time.time()
        capitals = [floor * (1 + k) for k in run.coverage]
        result = sim.run(run.tier, run.flow, run.variant, capitals, run.paths, sim.EPOCH_H if run.kind == "swept" else 0, args.workers)
        sim.save(run.name, capitals, result)
        record = {"run": run.__dict__ | {"coverage": list(run.coverage)}, "workers": args.workers, "seconds": round(time.time() - started),
                  "command": sys.argv[1:], "npz_sha256": hashlib.sha256((sim.DATA / f"{run.name}.npz").read_bytes()).hexdigest()[:16]}
        (sim.DATA / f"{run.name}.json").write_text(json.dumps(record, indent=1))
        print(run.name, record["seconds"], "s", flush=True)


def write(name: str, obj) -> None:
    (RESULTS / name).write_text(json.dumps(obj, indent=1, default=float) + "\n")


def read(name: str):
    return json.loads((RESULTS / name).read_text())


def stage_tranche(args):
    """Each unswept run's lanes through the tranche at every coupon (`analysis.coupon_grid`): the held-back
    closes, the notes' impairment and what the stakers keep, over 360-day years chained from its paths."""
    import numpy as np

    from coupon import analysis, sim

    floor = liquidity_floor()
    out = {}
    for run in plan():
        if run.kind != "unswept" or not (sim.DATA / f"{run.name}.npz").exists():
            continue
        data = sim.load(run.name)
        result, dip = analysis.daily_results(data)
        base = result[:, 0]  # The lane with no notes, which holds the house's own days under the caps of the floor.
        entry = {"tier": run.tier, "flow": run.flow, "variant": run.variant, "paths": run.paths,
                 "daily_result": {"mean": float(base.mean()), "std": float(base.std()),
                                  **{f"p{q}": float(np.quantile(base, q / 100)) for q in (1, 10, 50, 90)}},
                 "intraday_dip_p99": float(np.quantile(dip[:, 1], 0.99)), "worst_day": float(-base.min()),
                 "worst_dip": float(dip.max()), "coverage": {}}
        for lane, k in enumerate(run.coverage):
            if k:
                entry["coverage"][k] = analysis.coupon_grid(result[:, lane], dip[:, lane], floor, k * floor)
        out[run.name] = entry
        print(run.name, flush=True)
    write("tranche.json", {"floor": floor, "coupons": list(analysis.COUPONS), "years": analysis.YEARS, "runs": out})


def stage_income(args):
    """Each swept run's lanes: the 90-day distribution, the refused flow and the notes' marginal return; and
    each unswept run's own total gain against the swept run of its tier and flow."""
    import numpy as np

    from coupon import analysis, sim

    floor = liquidity_floor()
    out = {}
    for run in plan():
        if not (sim.DATA / f"{run.name}.npz").exists():
            continue
        data = sim.load(run.name)
        if run.kind == "swept":
            out[run.name] = {"tier": run.tier, "flow": run.flow, "variant": run.variant, "paths": run.paths,
                             "coverage": list(run.coverage), "lanes": analysis.income_rows(data, floor)}
        elif run.variant == "baseline":
            gain = np.asarray(data["nav_end"], float) - np.asarray(data["capitals"], float)[None, :]
            out[run.name] = {"tier": run.tier, "flow": run.flow, "variant": run.variant, "paths": run.paths, "coverage": list(run.coverage),
                             "gain_90d_mean": gain.mean(axis=0).tolist(), "spread_income_90d_mean": np.asarray(data["spread_income"]).mean(axis=0).tolist(),
                             "fee_90d_mean": np.asarray(data["fee"]).mean(axis=0).tolist(), "bad_debt_90d_mean": np.asarray(data["bad_debt"]).mean(axis=0).tolist(),
                             "p_nav_negative": float(np.asarray(data["ever_negative"]).mean())}
    write("income.json", {"floor": floor, "runs": out})


def stage_boost(args):
    """What each volume tier costs to earn by wash trading, and the boosts that make it a loss."""
    from coupon import boost
    from coupon.common import bounds, use_launch_caps

    use_launch_caps()
    from caps.common import genesis

    g = genesis()
    floor = liquidity_floor()
    costs = boost.farming_costs(g)
    cheapest = costs[0]["farming_bps"]
    volumes = [float(t["threshold"]) for t in g["params"]["volume_tiers"]]
    tranche_cap = 3 * floor  # The claims that the notes hold at k = 3 over the floor, which is the most that one holder can have at launch.
    owner_style = [0, 1000, 2500, 5000]  # The shape of the emissions boosts, for comparison.
    cap = bounds()["boost_bps"][1]
    guards = {"whole tranche": tranche_cap, "whole tranche at k = 5": 5 * floor, "a quarter": tranche_cap / 4, "a tenth": tranche_cap / 10, "$5M": 5e6, "$1M": 1e6}
    coupons = (400, 600, 800, 1000, 1200, 2000)
    write("boost.json", {
        "hold_s": 60.0, "fee_at_hold": costs[0]["fee"], "volumes": volumes, "tranche_claims": tranche_cap,
        "farming": costs, "cheapest": costs[0]["symbol"], "cheapest_bps": cheapest,
        "annual_cost": [boost.annual_cost(v, cheapest) for v in volumes],
        "tables": {g_name: {c: boost.table(volumes, cheapest, p, c, cap) for c in coupons} for g_name, p in guards.items()},
        "guards": guards,
        "owner_style": {"boosts": owner_style, "breakeven": {c: [boost.breakeven_principal(v, cheapest, c, b) for v, b in zip(volumes, owner_style)] for c in coupons}}})


def stage_notice(args):
    """The holders' request window under each cut notice, what the coupon costs the stakers while a change
    waits with the house earning nothing, and the quiet stretch's shortfall and its recovery."""
    from coupon import notice, propose, tranche

    floor = liquidity_floor()
    redemption = redemption_notice_days()
    claims = propose.COVERAGE_MULTIPLE * floor
    coupon = propose.coupon(read("tranche.json")["runs"], read("tranche.json")["coupons"])["coupon_bps"]
    cuts = (35, 42, 56, 70, 90, 120, 180)
    rows = []
    for cut in cuts:
        row = {"cut_days": cut, "request_window_days": notice.request_window_days(cut, redemption), "stretch_days": notice.stretch_days(cut)}
        q = tranche.quiet_recovery(coupon, claims, int(notice.stretch_days(cut)), 0.0)
        row["zero_income_shortfall"] = q["shortfall"]
        row["zero_income_shortfall_share"] = q["shortfall"] / floor
        rows.append(row)
    runs = read("tranche.json")["runs"]
    income = {"target flow, tier 0": runs["unswept_t0_target_baseline"]["daily_result"], "a quarter of target flow, tier 0": runs["unswept_t0_target_flow_x0.25"]["daily_result"]}
    quiet = []
    for days in (30, 90, 180, 365):
        for label, daily in income.items():
            for q_name in ("p10", "p50"):
                r = tranche.quiet_recovery(coupon, claims, days, daily[q_name])
                quiet.append({"quiet_days": days, "income": label, "daily_income": daily[q_name], "shortfall": r["shortfall"],
                              "shortfall_share": r["shortfall"] / floor, "recovery_days": r["recovery_days"], "day": q_name})
    write("notice.json", {"redemption_days": redemption, "vote_delay_days": notice.VOTE_DELAY_DAYS, "claims": claims, "coupon_bps": coupon,
                          "cuts": rows, "quiet": quiet})


def stage_report(args):
    from coupon import report

    report.write(RESULTS, read("tranche.json"), read("income.json"), read("boost.json"), read("notice.json"))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("stage", choices=["sim", "tranche", "income", "boost", "notice", "report"])
    parser.add_argument("--workers", type=int, default=3)
    parser.add_argument("--only", nargs="*", help="sim: runs whose name starts with one of these")
    parser.add_argument("--force", action="store_true", help="sim: run again what data/ holds")
    args = parser.parse_args()
    RESULTS.mkdir(exist_ok=True)
    globals()[f"stage_{args.stage}"](args)


if __name__ == "__main__":
    main()

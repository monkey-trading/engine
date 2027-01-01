"""Builds the per-market ceilings, tests them out of sample, and computes the evidence for the five ceiling choices.

The module reads `results/market_statistics.json`, which `run.py` writes. It proposes a ceiling for each market with
`ceilings.py`, and measures how often hourly moves would have exceeded each ceiling. It then prices the closing
paths, reversals and gap scenarios that the five choices of `ceiling-representation-proposal.md` rest on.

Run as a script, it writes `results/ceilings.csv`, `results/reversal_blended_spread.csv`,
`results/ceiling_effects.csv` and `results/ceilings.json`.

The module does not compute the hourly statistics, which `run.py` does. It does not write the report or the
figures, which `report.py` does.
"""

import csv
import importlib.util
import json
from decimal import Decimal as D
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent


def load(name):
    """Returns the module in `name`.py beside this file, loaded from its path."""
    spec = importlib.util.spec_from_file_location(name, ROOT / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CEILINGS, PATHS, SWEEP = load("ceilings"), load("closing_paths"), load("sweep")
RUN = load("run")
OPEN_FRACTIONS = PATHS.OPEN_FRACTIONS
# The price jump, as a fraction of the index, that the gap scenarios apply.
GAP_SHOCK = D("0.05")
# The stress minimum, in bps, that the operator requests in every gap scenario.
ATTACK_BPS = 100


def exceedances(rows, bars_path=RUN.REPO / "research/cap-calibration/data/derived/hourly_bars.npz"):
    """Adds to each row that has a proposed ceiling the share of hours whose need exceeds a ceiling, and returns `rows`.

    The share of validation hours over the calibration-only ceiling is an out-of-sample test. The shares of
    calibration and validation hours over the proposed ceiling are in sample, because the proposed ceiling uses
    the tails of both samples. A row with no proposed ceiling is left as it is.

    The pinned bars also hold markets that the launch genesis defers, so each row reads the column of its own
    symbol.
    """
    with np.load(bars_path, allow_pickle=False) as data:
        bars, unit, symbols = data["bars"], float(data["unit"]), data["symbols"].tolist()
    cutoff = RUN.CALIBRATION_WEEKS * 168
    for row in rows:
        if row["proposed_ceiling_bps"] is None:
            continue
        index = symbols.index(row["symbol"])
        args = (unit, row["max_divergence_bps"], row["max_age_ms"])
        row["validation_hours_over_calibration_ceiling"] = CEILINGS.exceedance(
            bars[cutoff:, index], *args, row["calibration_only_ceiling_bps"])
        row["calibration_hours_over_proposed_ceiling"] = CEILINGS.exceedance(
            bars[:cutoff, index], *args, row["proposed_ceiling_bps"])
        row["validation_hours_over_proposed_ceiling"] = CEILINGS.exceedance(
            bars[cutoff:, index], *args, row["proposed_ceiling_bps"])
    return rows


def effects(items, rows, params):
    """Returns the cost of closing, and the house's outcome in a 5% gap, for each margin band of each market.

    Each market with a proposed ceiling gets two rows for each margin band. The notional is the middle of the band,
    or the larger of twice the band's lower limit and 100,000 for the last band. In both cases the operator
    requests a close charge of `ATTACK_BPS` plus the top toxicity add-on. In case `at_ceiling` the market's ceiling
    caps the charge. In case `no_cap_operator_attack` the cap is 9,999 bps, the engine's largest ceiling.

    The `close_cost` fields of each row give that capped charge. The bad debt, the shortfall and the spread revenue
    come from `sweep.paired_gap`. In it, an account that is liquidated does not pay the toxicity add-on.

    Each row gives the cost of closing, as bps, in USD and as a percentage of the band's initial margin. It also
    gives the bad debt and the house's cash shortfall, with no house capital, when two opposite positions close
    after the 5% gap.
    """
    out = []
    ceilings = {row["symbol"]: row["proposed_ceiling_bps"] for row in rows}
    toxicity = CEILINGS.top_toxicity_bps(params)
    for item in items:
        spec = item["market"]
        ceiling = ceilings[spec["symbol"]]
        if ceiling is None:
            continue
        low = D(0)
        for band, tier in enumerate(spec["margin_tiers"]):
            high = D(tier["up_to"]) if "up_to" in tier else None
            notional = (low + high) / 2 if high is not None else max(low * 2, D(100_000))
            low = high if high is not None else low
            margin = SWEEP.margin_cost(notional, spec["margin_tiers"])
            for label, cap in (("at_ceiling", ceiling), ("no_cap_operator_attack", 9_999)):
                cost = SWEEP.charge(notional, min(cap, ATTACK_BPS + toxicity))
                gap = SWEEP.paired_gap(
                    notional=notional, margin_bps=tier["bps"], move=GAP_SHOCK, cap_bps=cap,
                    minimum_bps=ATTACK_BPS, toxicity_bps=toxicity, closeout_level_bps=params["closeout_level_bps"],
                    profit_fee_bps=params["profit_fee_bps"], capital=D(0), margin_tiers=spec["margin_tiers"],
                    self_quoted_jpy=spec["symbol"] == "USD-JPY")
                out.append({"symbol": spec["symbol"], "margin_band": band, "notional_usd": str(notional),
                            "case": label, "close_cost_bps": min(cap, ATTACK_BPS + toxicity),
                            "close_cost_usd": str(cost),
                            "close_cost_percent_initial_margin": str(round(cost / margin * 100, 4)),
                            "bad_debt_usd_in_5pct_gap": str(gap["bad_debt_usd"]),
                            "house_cash_shortfall_usd_zero_capital": str(gap["house_cash_shortfall_usd"]),
                            "spread_revenue_usd": str(gap["total_close_cost_usd"])})
    return out


def comparisons(rows):
    """Returns how the per-market registry compares with a single global ceiling.

    The global value is the largest proposed ceiling, and the strictest ceiling is the smallest. The result lists
    the markets whose global ceiling would exceed `BURDEN_LIMIT_PERCENT` of their smallest initial margin. It gives
    the number of markets whose ceiling is above the strictest. For each asset class, it gives the range of the
    class's ceilings. It also gives the headroom over the strictest ceiling that rejecting a higher value would
    strand.
    """
    live = [row for row in rows if row["proposed_ceiling_bps"] is not None]
    global_value = max(row["proposed_ceiling_bps"] for row in live)
    strictest = min(row["proposed_ceiling_bps"] for row in live)
    classes = {}
    for row in live:
        classes.setdefault(row["asset_class"], []).append(row)
    return {
        "global_value_bps": global_value, "strictest_ceiling_bps": strictest,
        "markets_whose_global_burden_exceeds_limit": [
            row["symbol"] for row in live
            if global_value / row["min_initial_margin_bps"] * 100 > CEILINGS.BURDEN_LIMIT_PERCENT],
        "markets_above_strictest": sum(row["proposed_ceiling_bps"] > strictest for row in live),
        "markets_total": len(live),
        "stranded_headroom_bps_by_class": {
            name: sorted({row["proposed_ceiling_bps"] - strictest for row in group})
            for name, group in classes.items()},
        "class_ranges_bps": {name: [min(r["proposed_ceiling_bps"] for r in group),
                                    max(r["proposed_ceiling_bps"] for r in group)]
                             for name, group in classes.items()},
        "global_burden_percent_of_min_margin_worst": max(
            global_value / row["min_initial_margin_bps"] * 100 for row in live),
    }


def gap_comparison(rows):
    """Returns what an uncapped operator charge does in a 5% gap, compared with the capped charge.

    The comparison covers each margin band of one market. The market is EUR-USD. When EUR-USD has no rows, as when
    it is blocked, the market is the first one in alphabetical order.

    When no market has rows, the function returns a dictionary whose `skipped` field gives the reason. It does not
    raise an error on an empty minimum.

    Raises `ValueError` when the bands of the market do not all have the same uncapped close charge.
    """
    by_symbol = {}
    for row in rows:
        by_symbol.setdefault(row["symbol"], {}).setdefault(row["margin_band"], {})[row["case"]] = row
    if not by_symbol:
        return {"market": None, "skipped": "no market has effects rows"}
    market = "EUR-USD" if "EUR-USD" in by_symbol else sorted(by_symbol)[0]
    by_band = by_symbol[market]
    reductions = [1 - D(pair["no_cap_operator_attack"]["house_cash_shortfall_usd_zero_capital"])
                  / D(pair["at_ceiling"]["house_cash_shortfall_usd_zero_capital"]) for pair in by_band.values()]
    ratios = [pair["no_cap_operator_attack"]["close_cost_bps"] / pair["at_ceiling"]["close_cost_bps"]
              for pair in by_band.values()]
    # The report states one uncapped charge, which it reads from the rows that become `ceiling_effects.csv`.
    uncapped = {pair["no_cap_operator_attack"]["close_cost_bps"] for pair in by_band.values()}
    if len(uncapped) != 1:
        raise ValueError(f"{market} has no single uncapped close charge: {sorted(uncapped)}")
    return {"market": market, "shortfall_reduction_min": float(min(reductions)),
            "shortfall_reduction_max": float(max(reductions)), "trader_cost_ratio": ratios[0],
            "uncapped_close_charge_bps": uncapped.pop()}


def reversal_summary(rows):
    """Returns, for each stress level, how many reversal rows exceed their ceiling and how many pure closes clamp.

    For each level the result has the number of rows. It has the number and share of rows whose blended spread
    exceeds the ceiling, and the largest blended spread. It also has the number and share of pure closes that the
    ceiling clamps. For each asset class, the result gives the share and the largest blended spread.
    """
    out = {}
    for level in ("calm", "elevated", "top"):
        subset = [row for row in rows if row["stress_level"] == level]
        # A position's pure close appears in the rows of every opening fraction. The count uses the rows of the
        # first opening fraction, so it counts each pure close once.
        closes = [row for row in subset if row["opening_over_closing"] == OPEN_FRACTIONS[0]]
        out[level] = {"cells": len(subset), "exceeding": sum(row["exceeds_ceiling"] for row in subset),
                      "share": sum(row["exceeds_ceiling"] for row in subset) / len(subset),
                      "max_blended_bps": max(row["blended_reversal_bps"] for row in subset),
                      "pure_closes": len(closes),
                      "pure_closes_clamped": sum(row["pure_close_clamped"] for row in closes),
                      "pure_close_clamped_share": sum(row["pure_close_clamped"] for row in closes) / len(closes)}
        for name in sorted({row["asset_class"] for row in subset}):
            group = [row for row in subset if row["asset_class"] == name]
            out[level][name] = {"share": sum(row["exceeds_ceiling"] for row in group) / len(group),
                                "max_blended_bps": max(row["blended_reversal_bps"] for row in group)}
    return out


def write_csv(path, rows):
    """Writes `rows` to `path` as CSV, with the columns in the order that they first appear.

    A row that lacks a column, such as a blocked market's, gets an empty value in it.
    """
    fieldnames = list(dict.fromkeys(key for row in rows for key in row))
    with path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=fieldnames, lineterminator="\n", restval="")
        writer.writeheader()
        writer.writerows(rows)


def build():
    """Returns the whole result, which `__main__` writes to the results directory.

    The result holds the input hashes, the engine revision, the objective and each market's row. It holds the
    comparison of the registry with a global value, and the reversal summaries with the proposed ceilings and with
    every ceiling at its floor. It also holds the gap comparison and the rounding evidence.

    The result holds the reversal rows and the effect rows too. `__main__` writes them to their own CSV files, and it
    leaves them out of `ceilings.json`.
    """
    statistics = json.loads((ROOT / "results/market_statistics.json").read_text())
    params = statistics["protocol_params"]
    rows = exceedances([CEILINGS.propose(item, params) for item in statistics["markets"]])
    ceilings = {row["symbol"]: row["proposed_ceiling_bps"] for row in rows if row["proposed_ceiling_bps"]}
    live = [item for item in statistics["markets"] if item["market"]["symbol"] in ceilings]
    levels, toxicity = PATHS.levels_from(params)
    reversals = PATHS.reversal_rows(live, ceilings, levels, toxicity)
    floors = {row["symbol"]: row["floor_bps"] for row in rows if row["proposed_ceiling_bps"]}
    at_floor = PATHS.reversal_rows(live, floors, levels, toxicity)
    effects_rows = effects(live, rows, params)
    return {
        "inputs": statistics["input_sha256"], "engine_revision": statistics["engine_revision"],
        "objective": {
            "need": "(max_divergence_bps + 1) + hourly tail move * sqrt(max_age_ms / 1h)",
            "selection_statistic": CEILINGS.SELECTION_STATISTIC,
            "markets_set_by_method": sum(
                row["calibration_only_ceiling_bps"] > row["floor_bps"] for row in rows if row["proposed_ceiling_bps"]),
            "floor": ("the market's launch close charge in tenths of a bp, rounded up to a whole bp: the widest "
                      "stress minimum and the top toxicity add-on, plus the first spread band at the widest size "
                      "multiplier"),
            "stress_and_toxicity_bps": CEILINGS.launch_close_charge_bps(params),
            "floor_range_bps": [min(floors.values()), max(floors.values())], "step_bps": CEILINGS.LAUNCH_STEP_BPS,
            "burden_limit_percent_of_min_initial_margin": CEILINGS.BURDEN_LIMIT_PERCENT,
            "owner_decisions": "the burden limit, the floor, and whether to adopt the tail statistic",
        },
        "markets": rows, "registry_vs_global": comparisons(rows),
        "reversal_summary": reversal_summary(reversals), "reversals": reversals,
        "reversal_summary_if_every_ceiling_were_its_floor": reversal_summary(at_floor),
        "gap_comparison": gap_comparison(effects_rows),
        "rounding": PATHS.rounding_rows(charge_bps=CEILINGS.launch_close_charge_bps(params)),
        "pure_close_excess_atoms_seeded": PATHS.pure_close_excess_atoms(top_toxicity_bps=toxicity),
        "effects": effects_rows,
    }


if __name__ == "__main__":
    result = build()
    results = ROOT / "results"
    write_csv(results / "ceilings.csv", [{k: (";".join(v) if isinstance(v, list) else v)
                                          for k, v in row.items()} for row in result["markets"]])
    write_csv(results / "reversal_blended_spread.csv", result.pop("reversals"))
    write_csv(results / "ceiling_effects.csv", result.pop("effects"))
    (results / "ceilings.json").write_text(json.dumps(result, indent=2, allow_nan=False) + "\n")
    proposed = [row for row in result["markets"] if row["proposed_ceiling_bps"] is not None]
    print(f"{len(proposed)} of {len(result['markets'])} markets have a proposed ceiling; the rest are blocked")

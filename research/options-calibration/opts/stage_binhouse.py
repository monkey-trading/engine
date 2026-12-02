"""The `binhouse` stage: payout caps, spread and cut-off for the binary book."""

import json
import math

import numpy as np

from opts import binhouse as H
from opts import io
from opts.common import CURRENCIES, RESULTS
from opts.binproposal import FLOOR_FROM_K
from opts.stage_binrules import LAG_BPS
from opts.stage_bounds import read_csv, write_csv

PATHS = 20_000
CHUNK = 4_000
BUDGET = 0.05  # of NAV, at the 99.9th percentile of the day's loss: the options' own (#1441)
QUANTILE = 0.999
KEEP = 0.9  # of the capacity at the loosest strike cap
RATIOS = (0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0)  # per-expiry cap over per-strike cap


def rules_for(cur, rules_json, short):
    """The rules of a currency from the stages' results (`binary_rules.json`, `short.json` and the tables beside them)."""
    shape = {x: (0.0, 0.0) for x in H.KINDS}  # a flat smile: the tail floors carry what its wings would
    floors = {}
    for r in read_csv(RESULTS / "tail_floors.csv"):
        if r["currency"] == cur:
            t = floors.setdefault(r["horizon"], {"up": [], "down": []})
            if r["k"] >= FLOOR_FROM_K:
                t["up"].append((r["k"], r["floor_up"]))
                t["down"].append((r["k"], r["floor_down"]))
    k = rules_json[cur]["kinds"]
    return H.Rules(alpha={x: k[x]["alpha"] for x in H.KINDS}, half_rungs={x: math.ceil(k[x]["half_width_sd"] / k[x]["alpha"]) for x in H.KINDS},
                   window_h={x: k[x]["window_min"] / 60.0 for x in H.KINDS}, cutoff_h={x: k[x]["cutoff_min"] / 60.0 for x in H.KINDS},
                   base_spread={x: k[x]["base_spread"] for x in H.KINDS}, lag_bps=LAG_BPS[cur], max_spread=k["hourly"]["max_spread"], floors=floors, ratio=short["ratios"],
                   shape=shape, profile=tuple(short["hour_profile"]))


def simulate(cur, rules, mix, seed, paths=PATHS):
    """Unit-scale results per kind over `paths` random days, in chunks; arrays (paths, series)."""
    hours, ret, d = io.hour_series(cur)
    day = H.Day(hours, ret, d)
    starts = day.starts()
    rng = np.random.default_rng(seed)
    u_all = rng.choice(starts, paths)
    tilt_all = rng.beta(*mix.tilt, paths)
    parts = {k: [] for k in H.KINDS}
    for lo in range(0, paths, CHUNK):
        u, tilt = u_all[lo:lo + CHUNK], tilt_all[lo:lo + CHUNK]
        for k in H.KINDS:
            parts[k].append(H.run_kind(day, u, k, rules, mix, rng, tilt))
    return {k: {f: np.concatenate([p[f] for p in v]) for f in v[0]} for k, v in parts.items()}


def size(results, ratio, budget=BUDGET, quantile=QUANTILE, weights=None):
    """Caps for one ratio: each kind's standalone loss at the quantile gets an equal share of the budget, then all caps
    scale together until the day's loss at the quantile meets it. Shares of NAV."""
    weights = weights or {k: 1.0 / len(results) for k in results}
    unit = H.day_totals(results, {k: (1.0, ratio) for k in results})
    a = {k: weights[k] * budget / float(np.quantile(-unit[k]["pnl"], quantile)) for k in results}
    total = sum(a[k] * unit[k]["pnl"] for k in results)
    gamma = budget / float(np.quantile(-total, quantile))
    caps = {k: (gamma * a[k], gamma * a[k] * ratio) for k in results}
    scaled = H.day_totals(results, caps)
    pnl = sum(scaled[k]["pnl"] for k in results)
    gross = sum(scaled[k]["gross"] for k in results)
    inc = sum(scaled[k]["spread_income"] for k in results)
    binds = {}
    for k in results:
        lam, e = H.scale_to_caps(results[k], *caps[k])
        live = results[k]["exists"] & (results[k]["gross"] > 0)
        binds[k] = float(np.mean(e[live]))
    q = {f"q{p * 100:g}": float(np.quantile(-pnl, p)) for p in (0.5, 0.9, 0.99, 0.999, 0.9999)}
    return {"ratio": ratio, "caps": caps, "loss_q": q, "capacity_gross_per_day": float(gross.mean()), "income_per_day": float(inc.mean()),
            "mean_pnl_per_day": float(pnl.mean()), "expiry_cap_binds": binds,
            "by_kind_loss_q99.9": {k: float(np.quantile(-scaled[k]["pnl"], QUANTILE)) for k in results}}


def size_at(results, caps):
    """The day's loss quantiles, gross volume and spread income of the base flow at given caps {kind: (strike, expiry)}."""
    scaled = H.day_totals(results, caps)
    pnl = sum(scaled[k]["pnl"] for k in results)
    return {"loss_q": {f"q{p * 100:g}": float(np.quantile(-pnl, p)) for p in (0.5, 0.9, 0.99, 0.999, 0.9999)},
            "capacity_gross_per_day": float(sum(scaled[k]["gross"] for k in results).mean()),
            "income_per_day": float(sum(scaled[k]["spread_income"] for k in results).mean())}


def choose_ratio(results, **kw):
    """The tightest per-strike cap that keeps `KEEP` of the capacity the loosest one allows: the per-expiry cap does the work,
    and a strike cap tighter than that only throttles a single strike's gross payout."""
    table = [size(results, r, **kw) for r in RATIOS]
    most = max(t["capacity_gross_per_day"] for t in table)
    ok = [t for t in table if t["capacity_gross_per_day"] >= KEEP * most]
    return max(ok, key=lambda t: t["ratio"]), table


FLOW_CASES = ("base", "flow leans harder (tilt Beta(2 2))", "no longshot habit", "strong longshot habit", "flow on the near strikes",
              "flow on all strikes alike", "half the trades a series", "twice the trades a series")


def safe_caps(case_rows, ratio):
    """Per kind, the smallest per-expiry cap any of the flow cases gives, and the per-strike cap that goes with it: the
    caps under which the day's loss at the quantile is within the budget whichever of the flows clients bring."""
    out = {}
    for k in H.KINDS:
        ce = min(r[f"expiry_cap_{k}"] for r in case_rows if r["case"] in FLOW_CASES)
        out[k] = (ce / ratio, ce)
    return out


def cases(cur, rules, rules_json, short):
    """The proposal's sizing under other flow, a longer or shorter cut-off, a smaller or larger budget."""
    base = H.Mix()
    out = [("base", rules, base, BUDGET)]
    out += [("budget 2.5%", rules, base, 0.025), ("budget 10%", rules, base, 0.10)]
    out += [("flow leans harder (tilt Beta(2 2))", rules, H.Mix(tilt=(2.0, 2.0)), BUDGET), ("no longshot habit", rules, H.Mix(longshot=0.0), BUDGET),
            ("strong longshot habit", rules, H.Mix(longshot=0.8), BUDGET), ("flow on the near strikes", rules, H.Mix(near_weight=0.5), BUDGET),
            ("flow on all strikes alike", rules, H.Mix(near_weight=100.0), BUDGET), ("half the trades a series", rules, H.Mix(trades={k: v / 2 for k, v in base.trades.items()}), BUDGET),
            ("twice the trades a series", rules, H.Mix(trades={k: v * 2 for k, v in base.trades.items()}), BUDGET)]
    for c in (5, 30, 60):
        out.append((f"cut-off {c} minutes", H.Rules(**{**rules.__dict__, "cutoff_h": {k: max(c, rules.window_h[k] * 60) / 60.0 for k in H.KINDS}}), base, BUDGET))
    return out


def run(derived):
    short = json.loads((RESULTS / "short.json").read_text())
    rules_json = json.loads((RESULTS / "binary_rules.json").read_text())
    mix = H.Mix()
    out, tables, case_rows, flow_rows = {}, [], [], []
    for ci, cur in enumerate(CURRENCIES):
        rules = rules_for(cur, rules_json, short[cur])
        results = simulate(cur, rules, mix, 1487 + ci)
        best, table = choose_ratio(results)
        for t in table:
            tables.append({"currency": cur, "ratio": t["ratio"], "capacity_gross_per_day": t["capacity_gross_per_day"],
                           "income_per_day": t["income_per_day"]} | {f"loss_{k}": v for k, v in t["loss_q"].items()}
                          | {f"cap_strike_{k}": t["caps"][k][0] for k in H.KINDS} | {f"expiry_binds_{k}": t["expiry_cap_binds"][k] for k in H.KINDS})
        out[cur] = best | {"paths": PATHS, "budget": BUDGET, "quantile": QUANTILE}
        mine, flows = [], {}
        for name, rl, mx, budget in cases(cur, rules, rules_json, short[cur]):
            res = results if name == "base" else simulate(cur, rl, mx, 1487 + ci)
            if name in FLOW_CASES:
                flows[name] = res
            t = size(res, best["ratio"], budget=budget)
            row = {"currency": cur, "case": name, "budget": budget, "capacity_gross_per_day": t["capacity_gross_per_day"], "income_per_day": t["income_per_day"]} | {
                f"expiry_cap_{k}": t["caps"][k][1] for k in H.KINDS} | {f"loss_{k}": v for k, v in t["loss_q"].items()}
            mine.append(row)
        case_rows += mine
        safe = safe_caps(mine, best["ratio"])
        at_safe = size_at(results, safe)
        for name, res in flows.items():
            at = size_at(res, safe)
            flow_rows.append({"currency": cur, "case": name} | {f"loss_{k}": v for k, v in at["loss_q"].items()} | {"capacity_gross_per_day": at["capacity_gross_per_day"]})
        out[cur]["caps_base"] = out[cur]["caps"]
        out[cur]["caps"] = safe
        out[cur]["loss_q_at_proposed_caps"] = at_safe["loss_q"]
        out[cur]["capacity_gross_per_day_at_proposed_caps"] = at_safe["capacity_gross_per_day"]
        out[cur]["income_per_day_at_proposed_caps"] = at_safe["income_per_day"]
    write_csv(RESULTS / "binary_ratio.csv", tables)
    write_csv(RESULTS / "binary_cases.csv", case_rows)
    write_csv(RESULTS / "binary_flows.csv", flow_rows)
    (RESULTS / "binary_house.json").write_text(json.dumps(out, indent=1, default=lambda x: list(x) if isinstance(x, tuple) else float(x)))
    return out

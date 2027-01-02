"""This module is the `binhouse` stage. It sizes the payout caps of the binary book of both markets against the same
days of client flow.

The stage simulates the house's day, with `opts.binhouse`, for the daily and weekly series of BTC and ETH together. It
then sizes the caps so that the loss of the whole book meets the budget, and it repeats the sizing under other flows. It
writes `binary_ratio.csv`, `binary_cases.csv`, `binary_flows.csv` and `binary_house.json` into `results/`.

This module does not model a day. `opts.binhouse` does that. It does not choose the window, the cut-off or the base
spread. `opts.stage_binrules` does that.
"""

import json
import math

import numpy as np

from opts import binhouse as H
from opts import io
from opts.binproposal import FLOOR_FROM_K, LAUNCH_KINDS, WEEKLY_OFFSET_OF_DAILY_RUNG
from opts.common import CURRENCIES, RESULTS
from opts.stage_binrules import ALPHA, HALF_WIDTH_SD, LAG_BPS
from opts.stage_bounds import read_csv, write_csv

PATHS = 20_000
CHUNK = 4_000
# The loss budget, as a share of NAV, for the day's loss at the 99.9th percentile on both markets together. It equals
# the options' budget, `opts.stage_house.LOSS_BUDGET`.
BUDGET = 0.05
QUANTILE = 0.999
# The largest share of series in which a strike cap may bind. A strike cap is there for a concentrated book, not an
# ordinary one.
STRIKE_BINDS_MAX = 0.10
# The ratios tried, of the per-expiry cap over the per-strike cap.
RATIOS = (0.0625, 0.125, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0)
FLOW_CASES = ("base", "flow leans harder (tilt Beta(2 2))", "no longshot habit", "strong longshot habit", "flow on the near strikes",
              "flow on all strikes alike", "half the trades a series", "twice the trades a series")


def widest_weekly_step(cur):
    """Returns the widest weekly strike step in dollars that the ladder lists for `cur`, over the levels that it tried.

    The rows are those at the proposal's spacing and length.
    """
    return max(r["step_usd"] for r in read_csv(RESULTS / "ladder.csv")
               if r["currency"] == cur and r["kind"] == "weekly" and r["alpha"] == ALPHA and r["half_width_sd"] == HALF_WIDTH_SD)


def rules_for(cur, rules_json, short, spot=None):
    """Returns the rules of a currency, from the stages' results.

    The results are `binary_rules.json` in `rules_json`, `short.json` in `short`, and the tables beside them. When
    `spot` is given, it is the index's reference price. The daily and weekly strikes are then on the proposal's
    grids, `H.Grid`, in place of exact multiples of a deviation. The phase of the lattices is drawn over the widest
    weekly step that the ladder lists at that price, over every level.
    """
    shape = {x: (0.0, 0.0) for x in H.KINDS}  # A flat smile, because the tail floors carry what its wings would.
    floors = {}
    for r in read_csv(RESULTS / "tail_floors.csv"):
        if r["currency"] == cur and r["k"] >= FLOOR_FROM_K:
            t = floors.setdefault(r["horizon"], {"up": [], "down": []})
            t["up"].append((r["k"], r["floor_up"]))
            t["down"].append((r["k"], r["floor_down"]))
    k = rules_json[cur]["kinds"]
    return H.Rules(alpha={x: k[x]["alpha"] for x in H.KINDS}, half_rungs={x: math.ceil(k[x]["half_width_sd"] / k[x]["alpha"]) for x in H.KINDS},
                   window_h={x: k[x]["window_min"] / 60.0 for x in H.KINDS}, cutoff_h={x: k[x]["cutoff_min"] / 60.0 for x in H.KINDS},
                   base_spread={x: k[x]["base_spread"] for x in H.KINDS}, lag_bps=LAG_BPS[cur], max_spread=k["hourly"]["max_spread"],
                   floors=floors, ratio=short["ratios"], shape=shape, profile=tuple(short["hour_profile"]),
                   grid=spot and H.Grid(spot, widest_weekly_step(cur), WEEKLY_OFFSET_OF_DAILY_RUNG))


def simulate(rules_by, mix, seed, paths=PATHS):
    """Returns the results of `paths` windows of the house's day, as unit-scale arrays, as `{(market, kind): arrays}`.

    Each array has the shape `(paths, series)`. The windows are drawn from the days that both markets have, and are
    run in chunks. Both markets trade the same windows and share each path's lean.
    """
    days = {cur: H.Day(*io.hour_series(cur)) for cur in rules_by}
    lookback = 192 if any(r.grid for r in rules_by.values()) else 168  # A week's days use the step of the Friday listing before them.
    starts = sorted(set.intersection(*[set(d.starts(lookback).tolist()) for d in days.values()]))
    rng = np.random.default_rng(seed)
    u_all = rng.choice(np.array(starts, int), paths)
    tilt_all = rng.beta(*mix.tilt, paths)
    phase_all = {cur: rng.random(paths) for cur, r in rules_by.items() if r.grid}  # Where each market's index sits against the lattices.
    parts = {(cur, k): [] for cur in rules_by for k in LAUNCH_KINDS}
    for lo in range(0, paths, CHUNK):
        u, tilt = u_all[lo:lo + CHUNK], tilt_all[lo:lo + CHUNK]
        for cur, day in days.items():
            eps = rng.standard_normal((len(u), H.SETTLE_NOISE_SLOTS))  # One noise for every kind that settles at the same hour.
            for k in LAUNCH_KINDS:
                phase = phase_all[cur][lo:lo + CHUNK] if cur in phase_all else None
                parts[(cur, k)].append(H.run_kind(day, u, k, rules_by[cur], mix, rng, tilt, eps, phase))
    return {key: {f: np.concatenate([p[f] for p in v]) for f in v[0]} for key, v in parts.items()}


def loss_quantiles(pnl):
    """Returns the quantiles 0.5, 0.9, 0.99, 0.999 and 0.9999 of the loss, which is the negative of `pnl`."""
    return {f"q{p * 100:g}": float(np.quantile(-pnl, p)) for p in (0.5, 0.9, 0.99, 0.999, 0.9999)}


def size(results, ratio, budget=BUDGET, quantile=QUANTILE, weights=None):
    """Returns the caps for one ratio, as shares of NAV, with the measures of the book at those caps.

    Each key's standalone loss at the quantile gets an equal share of the budget, unless `weights` gives another share.
    Then all the caps are scaled together until the loss of the whole book at the quantile meets the budget.
    """
    weights = weights or {key: 1.0 / len(results) for key in results}
    unit = H.day_totals(results, {key: (1.0, ratio) for key in results})
    a = {key: weights[key] * budget / float(np.quantile(-unit[key]["pnl"], quantile)) for key in results}
    gamma = budget / float(np.quantile(-sum(a[key] * unit[key]["pnl"] for key in results), quantile))
    caps = {key: (gamma * a[key], gamma * a[key] * ratio) for key in results}
    return {"ratio": ratio, "caps": caps} | measure(results, caps)


def measure(results, caps):
    """Returns the measures of the book at the caps.

    The measures are the loss quantiles, the gross volume, the spread income and how often the per-expiry cap binds. The
    argument `caps` is `{key: (strike cap, expiry cap)}`.
    """
    scaled = H.day_totals(results, caps)
    pnl = sum(scaled[key]["pnl"] for key in results)
    binds = {}
    for key, res in results.items():
        _, e = H.scale_to_caps(res, *caps[key])
        live = res["exists"] & (res["gross"] > 0)
        binds[key] = float(np.mean(e[live]))
    by_cur = {cur: loss_quantiles(sum(scaled[key]["pnl"] for key in results if key[0] == cur)) for cur in {key[0] for key in results}}
    return {"loss_q": loss_quantiles(pnl), "loss_q_by_market": by_cur, "capacity_gross_per_day": float(sum(scaled[key]["gross"] for key in results).mean()),
            "income_per_day": float(sum(scaled[key]["spread_income"] for key in results).mean()), "mean_pnl_per_day": float(pnl.mean()),
            "expiry_cap_binds": binds,
            "loss_q99.9_by_key": {key: float(np.quantile(-scaled[key]["pnl"], QUANTILE)) for key in results}}


def choose_ratio(results, **kw):
    """Returns the table row of the tightest strike cap that meets the limit, and the table.

    A strike cap meets the limit when it binds in at most `STRIKE_BINDS_MAX` of the series of every market and kind. The
    per-expiry cap does the work, because a strike cap that is tighter than that only throttles volume at the same risk.
    When no ratio qualifies, the function returns the row of the smallest ratio.
    """
    table = [size(results, r, **kw) for r in RATIOS]
    ok = [t for t in table if all(1.0 - b <= STRIKE_BINDS_MAX for b in t["expiry_cap_binds"].values())]
    return (max(ok, key=lambda t: t["ratio"]) if ok else min(table, key=lambda t: t["ratio"])), table


def safe_caps(case_caps, ratio):
    """Returns the safe caps for each key, as `(strike cap, expiry cap)`.

    The expiry cap of a key is the smallest that any of the flow cases gives. The strike cap is that cap over `ratio`.
    Under these caps, the day's loss at the quantile is within the budget whichever of the flows clients bring.
    """
    keys = case_caps[0].keys()
    return {key: (min(c[key][1] for c in case_caps) / ratio, min(c[key][1] for c in case_caps)) for key in keys}


def cases(rules_by):
    """Returns the proposal's sizing under other flow, a longer or shorter cut-off, and a smaller or larger budget.

    Each case is a tuple of the name, the rules, the mix and the budget.
    """
    base = H.Mix()
    out = [("base", rules_by, base, BUDGET), ("budget 2.5%", rules_by, base, 0.025), ("budget 10%", rules_by, base, 0.10),
           ("flow leans harder (tilt Beta(2 2))", rules_by, H.Mix(tilt=(2.0, 2.0)), BUDGET), ("no longshot habit", rules_by, H.Mix(longshot=0.0), BUDGET),
           ("strong longshot habit", rules_by, H.Mix(longshot=0.8), BUDGET), ("flow on the near strikes", rules_by, H.Mix(near_weight=0.5), BUDGET),
           ("flow on all strikes alike", rules_by, H.Mix(near_weight=100.0), BUDGET),
           ("half the trades a series", rules_by, H.Mix(trades={k: v / 2 for k, v in base.trades.items()}), BUDGET),
           ("twice the trades a series", rules_by, H.Mix(trades={k: v * 2 for k, v in base.trades.items()}), BUDGET)]
    for c in (30, 60):
        # Every listed kind has a 30-minute window, so a shorter cut-off would run as 30. A cut-off never passes three
        # quarters of a bet's life.
        longer = {cur: H.Rules(**{**r.__dict__, "cutoff_h": {k: min(max(c / 60.0, r.window_h[k]), 0.75 * H.LIFE_H[k]) for k in H.KINDS}})
                  for cur, r in rules_by.items()}
        out.append((f"cut-off {c} minutes", longer, base, BUDGET))
    return out


def run(derived):
    """Runs the sizing, writes its tables and `binary_house.json`, and returns the result."""
    short = json.loads((RESULTS / "short.json").read_text())
    rules_json = json.loads((RESULTS / "binary_rules.json").read_text())
    ladder = json.loads((RESULTS / "ladder.json").read_text())
    rules_by = {cur: rules_for(cur, rules_json, short[cur], ladder[cur]["spot"]) for cur in CURRENCIES}
    seed = 1487
    results = simulate(rules_by, H.Mix(), seed)
    best, table = choose_ratio(results)
    tables = [{"ratio": t["ratio"], "capacity_gross_per_day": t["capacity_gross_per_day"], "income_per_day": t["income_per_day"]}
              | {f"loss_{k}": v for k, v in t["loss_q"].items()} | {f"cap_strike_{c}_{k}": t["caps"][(c, k)][0] for c in CURRENCIES for k in LAUNCH_KINDS}
              | {f"expiry_binds_{c}_{k}": t["expiry_cap_binds"][(c, k)] for c in CURRENCIES for k in LAUNCH_KINDS} for t in table]
    case_rows, case_caps, flows = [], [], {}
    for name, rl, mx, budget in cases(rules_by):
        res = results if name == "base" else simulate(rl, mx, seed)
        if name in FLOW_CASES:
            flows[name] = res
        t = size(res, best["ratio"], budget=budget)
        if name in FLOW_CASES:
            case_caps.append(t["caps"])
        case_rows.append({"case": name, "budget": budget, "capacity_gross_per_day": t["capacity_gross_per_day"], "income_per_day": t["income_per_day"]}
                         | {f"expiry_cap_{c}_{k}": t["caps"][(c, k)][1] for c in CURRENCIES for k in LAUNCH_KINDS} | {f"loss_{k}": v for k, v in t["loss_q"].items()})
    safe = safe_caps(case_caps, best["ratio"])
    final = measure(results, safe)
    flow_rows = []
    for name, res in flows.items():
        at = measure(res, safe)
        flow_rows.append({"case": name} | {f"loss_{k}": v for k, v in at["loss_q"].items()} | {f"loss_{c}_q99.9": at["loss_q_by_market"][c]["q99.9"] for c in CURRENCIES}
                         | {"capacity_gross_per_day": at["capacity_gross_per_day"]})
    write_csv(RESULTS / "binary_ratio.csv", tables)
    write_csv(RESULTS / "binary_cases.csv", case_rows)
    write_csv(RESULTS / "binary_flows.csv", flow_rows)
    plain = {k: v for k, v in final.items() if k not in ("expiry_cap_binds", "loss_q99.9_by_key")}
    out = {"ratio": best["ratio"], "paths": PATHS, "budget": BUDGET, "quantile": QUANTILE, "joint": plain,
           "expiry_cap_binds": {f"{c}_{k}": v for (c, k), v in best["expiry_cap_binds"].items()}}
    for cur in CURRENCIES:
        out[cur] = {"caps": {k: safe[(cur, k)] for k in LAUNCH_KINDS}, "caps_base": {k: best["caps"][(cur, k)] for k in LAUNCH_KINDS},
                    "loss_q_at_proposed_caps": final["loss_q_by_market"][cur], "ratio": best["ratio"], "budget": BUDGET}
    (RESULTS / "binary_house.json").write_text(json.dumps(out, indent=1, default=_plain))
    return out


def _plain(x):
    """Returns `x` as a value that `json` writes. A tuple becomes a list, and anything else becomes a float."""
    if isinstance(x, tuple):
        return list(x)
    return float(x)

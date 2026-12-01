"""The `house` stage: Monte Carlo of the house's book, its caps and the spread that covers its loss."""

import csv
import json

import numpy as np

from opts import bounds as B
from opts import house as H
from opts import io
from opts.common import CURRENCIES, HOUR_MS, RESULTS
from opts.stage_bounds import MAX_FIT_RMSE, read_csv

PATHS = 12_000
HORIZON_H = 24
LOSS_BUDGET = 0.05  # of NAV, at the 99.9th percentile of the horizon's loss
QUANTILE = 0.999
SPREAD_QUANTILES = (0.99, 0.999)
STRESS_Q = 0.999


def states_of(daily):
    """(N, 6) of the days with both classes fitted, and the same-expiry day changes' residual triples."""
    by = {}
    for r in daily:
        if r["rmse"] <= MAX_FIT_RMSE:
            by.setdefault(r["date"], {})[r["cls"]] = r
    st = [[d["weekly"]["atm"], d["weekly"]["skew"], d["weekly"]["curv"], d["monthly"]["atm"], d["monthly"]["skew"], d["monthly"]["curv"]]
          for d in by.values() if len(d) == 2]
    return np.array(st)


def residuals(daily, cur):
    """Per class: beta of the day's change in ATM on the index's change, and the residual triples
    (ATM less beta times the index's change, skew, curvature) of same-expiry day changes."""
    ts, op, _ = io.dvol(cur, 3600)
    look = dict(zip(ts.tolist(), op.tolist()))
    res, beta = {}, {}
    good = [r for r in daily if r["rmse"] <= MAX_FIT_RMSE]
    for cls in ("weekly", "monthly"):
        by = {}
        for r in good:
            if r["cls"] == cls:
                by.setdefault(r["expiry_ms"], []).append(r)
        rows = []
        for lst in by.values():
            lst.sort(key=lambda r: r["date"])
            for a, b in zip(lst[:-1], lst[1:]):
                if B._days(a["date"], b["date"]) != 1:
                    continue
                t1 = _ms(b["date"]) + 13 * HOUR_MS
                t0 = t1 - 24 * HOUR_MS
                if t1 in look and t0 in look:
                    rows.append((b["atm"] - a["atm"], look[t1] - look[t0], b["skew"] - a["skew"], b["curv"] - a["curv"]))
        x = np.array(rows)
        bt, _ = B.regress_beta(x[:, 0], x[:, 1])
        beta[cls] = bt
        res[cls] = np.stack([x[:, 0] - bt * x[:, 1], x[:, 2], x[:, 3]], axis=1)
    return beta, res


def _ms(date):
    from datetime import datetime, timezone

    return int(datetime.strptime(date, "%Y-%m-%d").replace(tzinfo=timezone.utc).timestamp() * 1000)


def simulate(cur, daily, rng, mix, paths=PATHS, horizon_h=HORIZON_H, only_cap_hours=False, stress_q=STRESS_Q):
    """Unit-scale outputs per path: Greeks, gross vega traded, and P&L over the horizon."""
    states = states_of(daily)
    beta, res = residuals(daily, cur)
    hours, ret, d = io.hour_series(cur, only_cap_hours)
    r_w, d_w = H.windows(ret, d, horizon_h)
    book = H.draw_book(rng, states, mix, paths)
    pick = rng.integers(0, len(r_w), paths)
    scale = np.sqrt(horizon_h / 24.0)
    d_atm, d_skew, d_curv = (np.zeros((paths, 3)) for _ in range(3))
    drawn = {c: res[c][rng.integers(0, len(res[c]), paths)] * scale for c in ("weekly", "monthly")}  # one triple a class
    for e, c in enumerate(("weekly", "weekly", "monthly")):
        d_atm[:, e] = beta[c] * d_w[pick] + drawn[c][:, 0]
        d_skew[:, e], d_curv[:, e] = drawn[c][:, 1], drawn[c][:, 2]
    delta, gamma, vega = H.greeks(book)
    pl = H.pnl(book, r_w[pick], d_atm, d_skew, d_curv, horizon_h / 8760.0)
    return {"delta": delta, "gamma": gamma, "vega": vega, "gross_vega": H.gross_vega(book), "pnl": pl,
            "z_spot": float(np.quantile(np.abs(r_w), stress_q)),
            "z_vol": float(np.quantile(np.abs(beta["weekly"] * d_w), stress_q)), "beta": beta,
            "windows": len(r_w)}


def caps_from(sim, budget=LOSS_BUDGET, quantile=QUANTILE, sizing=None, lam=None):
    """Scale the equal-loss caps until the loss quantile at the caps meets the budget.

    `sizing` is (z_spot, z_vol) of the window the caps are sized on, by default the simulation's own; `lam`
    fixes the scale of the caps, to read the loss and spread of another window at caps already chosen.
    """
    d0, g0, v0 = H.size_caps(*(sizing or (sim["z_spot"], sim["z_vol"])))
    s = np.minimum.reduce([d0 / np.maximum(np.abs(sim["delta"]), 1e-12), g0 / np.maximum(np.abs(sim["gamma"]), 1e-12),
                           v0 / np.maximum(np.abs(sim["vega"]), 1e-12)])
    loss = -s * sim["pnl"]
    lam = budget / float(np.quantile(loss, quantile)) if lam is None else lam
    which = np.argmin(np.stack([d0 / np.maximum(np.abs(sim["delta"]), 1e-12), g0 / np.maximum(np.abs(sim["gamma"]), 1e-12),
                                v0 / np.maximum(np.abs(sim["vega"]), 1e-12)]), axis=0)
    gv = float(np.mean(s * sim["gross_vega"]))  # vega clients traded to build a book at the caps, per vol point of spread
    return {"delta_share": lam * d0, "gamma_share": lam * g0, "vega_share": lam * v0, "lambda": lam,
            "loss_q": {f"q{q * 100:g}": float(lam * np.quantile(loss, q)) for q in (0.5, 0.9, 0.99, 0.999, 0.9999)},
            "binding": {n: float(np.mean(which == i)) for i, n in enumerate(("delta", "gamma", "vega"))},
            "spread_pts": {f"q{q * 100:g}": float(np.quantile(loss, q) / gv) for q in SPREAD_QUANTILES},
            "mean_gross_vega_over_net": float(np.mean(sim["gross_vega"] / np.maximum(np.abs(sim["vega"]), 1e-12)))}


def run(derived):
    from opts.house import Mix
    from opts.stage_bounds import write_csv

    out, rows = {}, []
    for ci, cur in enumerate(CURRENCIES):
        daily = read_csv(derived / f"daily_{cur}.csv")

        def sim_of(mix=Mix(), h=HORIZON_H, cap_only=False, stress_q=STRESS_Q):
            return simulate(cur, daily, np.random.default_rng(640 + ci), mix, horizon_h=h, only_cap_hours=cap_only, stress_q=stress_q)

        base_sim = sim_of()
        base = caps_from(base_sim)
        sizing = (base_sim["z_spot"], base_sim["z_vol"])
        out[cur] = base | {"z_spot": sizing[0], "z_vol": sizing[1], "beta": base_sim["beta"], "windows": base_sim["windows"],
                           "paths": PATHS, "budget": LOSS_BUDGET, "quantile": QUANTILE, "spread_by_horizon_h": {}}
        cases = [("base", None, base_sim, LOSS_BUDGET)]
        # the proposed caps over shorter windows: same books, same caps, the window's own shocks
        for h in (1, 4):
            cases.append((f"proposed caps over {h}h", h, sim_of(h=h), None))
        for name, mix, cap_only, budget, sq in (
                ("buyers 60%", Mix(buy_share=0.6), False, LOSS_BUDGET, STRESS_Q), ("buyers 95%", Mix(buy_share=0.95), False, LOSS_BUDGET, STRESS_Q),
                ("calls only", Mix(call_tilt=(30.0, 1.0)), False, LOSS_BUDGET, STRESS_Q),
                ("cap-study hours only", Mix(), True, LOSS_BUDGET, STRESS_Q), ("budget 2.5%", Mix(), False, 0.025, STRESS_Q),
                ("budget 10%", Mix(), False, 0.10, STRESS_Q), ("stress move at 99.5%", Mix(), False, LOSS_BUDGET, 0.995)):
            cases.append((name, HORIZON_H, sim_of(mix, cap_only=cap_only, stress_q=sq), budget))
        for name, h, sim, budget in cases:
            if name == "base":
                c, h = base, HORIZON_H
            elif budget is None:
                c = caps_from(sim, sizing=sizing, lam=base["lambda"])
                out[cur]["spread_by_horizon_h"][str(h)] = c["spread_pts"]
            else:
                c = caps_from(sim, budget)
            rows.append({"currency": cur, "case": name, "horizon_h": h, "delta_share": c["delta_share"],
                         "gamma_share": c["gamma_share"], "vega_share": c["vega_share"],
                         "loss_q99": c["loss_q"]["q99"], "loss_q99.9": c["loss_q"]["q99.9"],
                         "spread_q99_pts": c["spread_pts"]["q99"], "spread_q99.9_pts": c["spread_pts"]["q99.9"],
                         "binding_delta": c["binding"]["delta"], "binding_gamma": c["binding"]["gamma"],
                         "binding_vega": c["binding"]["vega"], "z_spot": sim["z_spot"], "z_vol": sim["z_vol"]})
        out[cur]["spread_by_horizon_h"][str(HORIZON_H)] = base["spread_pts"]
    write_csv(RESULTS / "house_cases.csv", rows)
    (RESULTS / "house.json").write_text(json.dumps(out, indent=1))
    return out

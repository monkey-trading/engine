"""The `binproposal` stage: the stages' figures rounded into the binary proposal, and how often history met its bounds."""

import json

import numpy as np

from opts import bounds as B
from opts import io
from opts import binproposal as P
from opts.bounds import round_down, round_up
from opts.common import CURRENCIES, RESULTS
from opts.binproposal import FLOOR_FROM_K
from opts.stage_binrules import LAG_BPS
from opts.stage_bounds import read_csv, write_csv

STALENESS_CANDIDATES_MIN = (1, 2, 5, 10, 15, 30)
STALE_PRICE_ERROR = 0.01  # a quote's price may be wrong by a cent from a level that has moved since
VEGA_PRICE_PER_POINT = 0.006  # a rung one standard deviation out at 40 points moves 0.6 cent for a vol point (phi(1) / 0.4 / 100)


def all_ratios(short):
    """Every ratio of the quoted level to the volatility index: the hourly one of each UTC hour, the daily and the weekly."""
    return list(short["ratios_by_hour"]) + [short["ratios"]["daily"], short["ratios"]["weekly"]]


def quoted_levels(cur, short):
    """The quoted level of every hour of the index's history, for each kind: DVOL times its ratio (hourly: its hour's)."""
    ts, _, close = io.dvol(cur, 3600)
    hod = ((ts // 3_600_000) % 24).astype(int)
    return {"hourly": close * np.array(short["ratios_by_hour"])[hod], "daily": close * short["ratios"]["daily"],
            "weekly": close * short["ratios"]["weekly"]}


def bounds_for(cur, short):
    """Bounds on the quoted level, as the options' smile has them: its floor and ceiling, its step a minute and an hour,
    and the age at which a quote may still be used. The level is the volatility index times a ratio, so each is the index's
    own figure times the largest ratio."""
    lv = quoted_levels(cur, short)
    hi = max(all_ratios(short))
    ts_m, _, close_m = io.dvol(cur, 60)
    ts_h, open_h, _ = io.dvol(cur, 3600)
    minute = B.step_table(close_m, 1, (1,), ts=ts_m, ts_step=60_000)[1]["q99.99"]
    hour = float(np.quantile(B.changes(open_h, 1, ts_h, 3_600_000), 0.999))
    drift = B.step_table(close_m, 1, STALENESS_CANDIDATES_MIN, ts=ts_m, ts_step=60_000)
    points = STALE_PRICE_ERROR / VEGA_PRICE_PER_POINT
    ok = [m for m in STALENESS_CANDIDATES_MIN if drift[m]["q99.9"] * hi <= points]
    return {"level_floor_pts": round_down(min(float(x.min()) for x in lv.values()), 5.0),
            "level_ceiling_pts": round_up(1.1 * max(float(x.max()) for x in lv.values()), 25.0),
            "step_minute_pts": round_up(minute * hi, 0.25), "step_hour_pts": round_up(hour * hi, 0.5),
            "staleness_ms": (max(ok) if ok else 1) * 60_000, "ratio_max": hi}


def hits(cur, v, short):
    """How often history met each proposed bound."""
    lv = np.concatenate(list(quoted_levels(cur, short).values()))
    ts_m, _, close_m = io.dvol(cur, 60)
    ts_h, open_h, _ = io.dvol(cur, 3600)
    rows = [{"currency": cur, "bound": "level floor", "value": v["level_floor_pts"], "observations": len(lv), "hits": int((lv < v["level_floor_pts"]).sum())},
            {"currency": cur, "bound": "level ceiling", "value": v["level_ceiling_pts"], "observations": len(lv), "hits": int((lv > v["level_ceiling_pts"]).sum())}]
    d = B.changes(close_m, 1, ts_m, 60_000) * v["ratio_max"]
    rows.append({"currency": cur, "bound": "step per minute (index change times the largest ratio)", "value": v["step_minute_pts"], "observations": len(d), "hits": int((d > v["step_minute_pts"]).sum())})
    d = B.changes(open_h, 1, ts_h, 3_600_000) * v["ratio_max"]
    rows.append({"currency": cur, "bound": "step per hour (index change times the largest ratio)", "value": v["step_hour_pts"], "observations": len(d), "hits": int((d > v["step_hour_pts"]).sum())})
    age = v["staleness_ms"] // 60_000
    d = B.changes(close_m, age, ts_m, 60_000) * v["ratio_max"]
    points = STALE_PRICE_ERROR / VEGA_PRICE_PER_POINT
    rows.append({"currency": cur, "bound": f"staleness: level drift over {age} minutes against {points:.2f} points", "value": age, "observations": len(d), "hits": int((d > points).sum())})
    for r in rows:
        r["share"] = r["hits"] / r["observations"]
    return rows


def run(derived):
    short = json.loads((RESULTS / "short.json").read_text())
    rules = json.loads((RESULTS / "binary_rules.json").read_text())
    house = json.loads((RESULTS / "binary_house.json").read_text())
    floors = read_csv(RESULTS / "tail_floors.csv")
    vals = {cur: bounds_for(cur, short[cur]) for cur in CURRENCIES}
    write_csv(RESULTS / "binary_hits.csv", [r for cur in CURRENCIES for r in hits(cur, vals[cur], short[cur])])
    prop = {"tick": P.TICK, "underlyings": {}}
    for cur in CURRENCIES:
        u = vals[cur] | {"lag_tenth_bps": int(round(LAG_BPS[cur] * 10)), "hour_factor": short[cur]["hour_profile"], "expiries": {}}
        for kind in P.KINDS:
            r = rules[cur]["kinds"][kind]
            cs, ce = house[cur]["caps"][kind]
            u["expiries"][kind] = {k: r[k] for k in ("window_min", "cutoff_min", "vol_ratio", "alpha", "half_width_sd", "base_spread", "payout_ceiling_usdc")} | {
                "cap_strike_tenth_bps": P.tenth_bps(cs), "cap_expiry_tenth_bps": P.tenth_bps(ce)}
        u["tail_floors"] = {h: {side: [(x["k"], x[f"floor_{side}"]) for x in floors if x["currency"] == cur and x["horizon"] == h and x["k"] >= FLOOR_FROM_K]
                                for side in ("up", "down")} for h, _ in P.HORIZON_UP_TO_MS}
        prop["underlyings"][cur] = u
    summary = []
    for cur in CURRENCIES:
        for kind in P.KINDS:
            e = prop["underlyings"][cur]["expiries"][kind]
            share = e["cap_strike_tenth_bps"] / 100_000
            summary.append({"currency": cur, "kind": kind, "window_min": e["window_min"], "cutoff_min": e["cutoff_min"], "base_spread": e["base_spread"],
                            "max_strike_payout_share": share, "max_expiry_payout_share": e["cap_expiry_tenth_bps"] / 100_000,
                            "max_strike_payout_usdc": e["payout_ceiling_usdc"], "nav_where_the_ceiling_binds": e["payout_ceiling_usdc"] / share})
    write_csv(RESULTS / "binary_proposal.csv", summary)
    (RESULTS / "binary_proposal.json").write_text(json.dumps(prop, indent=1))
    (RESULTS / "binary_proposal.toml").write_text(P.toml(prop))
    return prop

"""This module is the `binproposal` stage. It rounds the stages' figures into the binary proposal, and counts how
often history met its limits.

The stage reads the results of the earlier binary stages and writes `binary_hits.csv`, `binary_proposal.csv`,
`binary_proposal.json` and `binary_proposal.toml` into `results/`. It runs last of the binary stages.

This module does not hold the rules for the window, the cut-off, the spread and the ceilings, or format the proposal.
`opts.binproposal` does that. It also does not derive the figures that it rounds. The earlier binary stages do.
"""

import json
import math

import numpy as np

from opts import bounds as B
from opts import io
from opts.quote import all_ratios, bound_levels
from opts import binproposal as P
from opts.bounds import round_down, round_up
from opts.common import CURRENCIES, RESULTS
from opts.binproposal import FLOOR_FROM_K
from opts.stage_binrules import LAG_BPS
from opts.stage_bounds import read_csv, write_csv

# The ages of a quote, in minutes, that the staleness limit is chosen from.
STALENESS_CANDIDATES_MIN = (1, 2, 5, 10, 15, 30)
# The largest error of a price that a quote may carry from a level that has moved since the quote was made. It is one
# cent.
STALE_PRICE_ERROR = 0.01
# A yes price moves by at most this much for each unit of relative change of the level. The quoted price is `N(ln(S/K)
# / s)`, with no drift of the log index, where `s` is the level scaled to the bet's life. The price moves by `phi(z) *
# z` for a relative change of `s`, at the strike `z` standard deviations out. That is greatest at one standard
# deviation, where `phi(1) = 0.242`.
MOST_PRICE_PER_RELATIVE_MOVE = 0.2420


def stale_drift_limit():
    """Returns the relative change of the level that moves a price by `STALE_PRICE_ERROR` at the strike where it moves
    most.
    """
    return STALE_PRICE_ERROR / MOST_PRICE_PER_RELATIVE_MOVE


def relative_changes(close, w, ts, ts_step):
    """Returns the absolute changes `|ln(level after / level before)|` over `w` samples, for the windows with no
    missing bucket.

    The argument `ts_step` is the length of a bucket in the unit of `ts`.
    """
    c = np.log(np.asarray(close, float))
    d = np.abs(c[w:] - c[:-w])
    return d[(np.asarray(ts)[w:] - np.asarray(ts)[:-w]) == w * ts_step]


def bounds_for(cur, short):
    """Returns the limits on the quoted level, as the options' smile has them, for one currency.

    The limits are the level's floor and ceiling, its step a minute and an hour, and the age at which a quote may
    still be used. The quoted level is the volatility index times a ratio. The floor and the ceiling come from the
    quoted levels that `bound_levels` gives. The floor is the lowest level rounded down to 5 vol points. The ceiling
    is 1.1 times the highest level, rounded up to 25 vol points.

    Each step is the index's own step, times `ratio_max`, which is the largest multiple of the index that a bet is
    quoted at. It includes the busiest hour's factor. The step a minute uses the 99.99th percentile of the index's
    change in a minute. The step an hour uses the 99.9th percentile of its change in an hour.

    The staleness is the longest candidate age whose 99.9th percentile of the relative drift of the index is within
    `stale_drift_limit`. It is 1 minute when no candidate qualifies. The drift of the index is the drift of the level.
    """
    lv = bound_levels(cur, short)
    hi = max(all_ratios(short))
    ts_m, _, close_m = io.dvol(cur, 60)
    ts_h, open_h, _ = io.dvol(cur, 3600)
    minute = B.step_table(close_m, 1, (1,), ts=ts_m, ts_step=60_000)[1]["q99.99"]
    hour = float(np.quantile(B.changes(open_h, 1, ts_h, 3_600_000), 0.999))
    limit = stale_drift_limit()
    ok = [m for m in STALENESS_CANDIDATES_MIN if float(np.quantile(relative_changes(close_m, m, ts_m, 60_000), 0.999)) <= limit]
    return {"level_floor_pts": round_down(min(float(x.min()) for x in lv), 5.0),
            "level_ceiling_pts": round_up(1.1 * max(float(x.max()) for x in lv), 25.0),
            "step_minute_pts": round_up(minute * hi, 0.25), "step_hour_pts": round_up(hour * hi, 0.5),
            "staleness_ms": (max(ok) if ok else 1) * 60_000, "ratio_max": hi}


def hits(cur, v, short):
    """Returns one row for each proposed limit, with the number of observations in which history went beyond it.

    A row also has the share of observations that went beyond the limit.
    """
    lv = np.concatenate(bound_levels(cur, short))
    ts_m, _, close_m = io.dvol(cur, 60)
    ts_h, open_h, _ = io.dvol(cur, 3600)
    rows = [{"currency": cur, "bound": "level floor", "value": v["level_floor_pts"], "observations": len(lv), "hits": int((lv < v["level_floor_pts"]).sum())},
            {"currency": cur, "bound": "level ceiling", "value": v["level_ceiling_pts"], "observations": len(lv), "hits": int((lv > v["level_ceiling_pts"]).sum())}]
    d = B.changes(close_m, 1, ts_m, 60_000) * v["ratio_max"]
    rows.append({"currency": cur, "bound": "step per minute (index change times the largest ratio)", "value": v["step_minute_pts"], "observations": len(d), "hits": int((d > v["step_minute_pts"]).sum())})
    d = B.changes(open_h, 1, ts_h, 3_600_000) * v["ratio_max"]
    rows.append({"currency": cur, "bound": "step per hour (index change times the largest ratio)", "value": v["step_hour_pts"], "observations": len(d), "hits": int((d > v["step_hour_pts"]).sum())})
    age = v["staleness_ms"] // 60_000
    d = relative_changes(close_m, age, ts_m, 60_000)
    limit = stale_drift_limit()
    rows.append({"currency": cur, "bound": f"staleness: relative drift of the level over {age} minutes against {limit:.1%}", "value": age, "observations": len(d), "hits": int((d > limit).sum())})
    for r in rows:
        r["share"] = r["hits"] / r["observations"]
    return rows


def net_pair(pairs):
    """Returns the `(weekly step, daily step)` at which the weekly ceiling's net is taken.

    The argument `pairs` holds the pairs that a week can be listed with. The function selects the pairs at the smallest
    weekly step, which the gross ceiling is priced on. Of those, it returns the pair whose weekly push reaches the most
    daily strikes.
    """
    smallest = min(w for w, _ in pairs)
    return max((p for p in pairs if p[0] == smallest), key=lambda p: P.daily_strikes_in_reach(P.REACH * p[0], p[1], compatible=P.steps_compatible(*p)))


def run(derived):
    """Writes the binary proposal and the counts of how often history met its limits, and returns the proposal."""
    short = json.loads((RESULTS / "short.json").read_text())
    rules = json.loads((RESULTS / "binary_rules.json").read_text())
    house = json.loads((RESULTS / "binary_house.json").read_text())
    floors = read_csv(RESULTS / "tail_floors.csv")
    vals = {cur: bounds_for(cur, short[cur]) for cur in CURRENCIES}
    write_csv(RESULTS / "binary_hits.csv", [r for cur in CURRENCIES for r in hits(cur, vals[cur], short[cur])])
    prop = {"tick": P.TICK, "underlyings": {}}
    for cur in CURRENCIES:
        u = vals[cur] | {"lag_tenth_bps": math.ceil(LAG_BPS[cur] * 10 - 1e-9), "hour_factor": short[cur]["hour_profile"], "vol_ratio": short[cur]["ratios"], "expiries": {}}
        for kind in P.LAUNCH_KINDS:
            r = rules[cur]["kinds"][kind]
            cs, ce = house[cur]["caps"][kind]
            u["expiries"][kind] = {k: r[k] for k in ("window_min", "cutoff_min", "alpha", "half_width_sd", "base_spread", "payout_ceiling_usdc")} | {
                "cap_strike_tenth_bps": P.tenth_bps(cs), "cap_expiry_tenth_bps": P.tenth_bps(ce)}
        daily, weekly = u["expiries"]["daily"], u["expiries"]["weekly"]
        weekly["payout_ceiling_gross_usdc"] = weekly["payout_ceiling_usdc"]
        # The gross ceiling is priced on the push of the smallest weekly step that any level above the 10th percentile
        # lists. The week's dailies use the daily step that they were listed with. The net is therefore taken at the
        # pair with that weekly step whose push reaches the most daily strikes.
        pair = net_pair(rules[cur]["kinds"]["weekly"]["step_pairs_usd"])
        ok = P.steps_compatible(*pair)
        weekly["daily_strikes_in_reach"] = P.daily_strikes_in_reach(P.REACH * pair[0], pair[1], compatible=ok)
        weekly["payout_ceiling_usdc"] = P.weekly_ceiling_net_of_daily(weekly["payout_ceiling_gross_usdc"], daily["payout_ceiling_usdc"], P.REACH * pair[0], pair[1], compatible=ok)
        u["tail_floors"] = {h: {side: [(x["k"], x[f"floor_{side}"]) for x in floors if x["currency"] == cur and x["horizon"] == h and x["k"] >= FLOOR_FROM_K]
                                for side in ("up", "down")} for h, _ in P.LIFE_KNOTS_MS}
        prop["underlyings"][cur] = u
    summary = []
    for cur in CURRENCIES:
        for kind in P.LAUNCH_KINDS:
            e = prop["underlyings"][cur]["expiries"][kind]
            share = e["cap_strike_tenth_bps"] / 100_000
            summary.append({"currency": cur, "kind": kind, "window_min": e["window_min"], "cutoff_min": e["cutoff_min"], "base_spread": e["base_spread"],
                            "max_strike_payout_share": share, "max_expiry_payout_share": e["cap_expiry_tenth_bps"] / 100_000,
                            "max_strike_payout_usdc": e["payout_ceiling_usdc"], "nav_where_the_ceiling_binds": e["payout_ceiling_usdc"] / share})
    write_csv(RESULTS / "binary_proposal.csv", summary)
    (RESULTS / "binary_proposal.json").write_text(json.dumps(prop, indent=1))
    (RESULTS / "binary_proposal.toml").write_text(P.toml(prop))
    return prop

"""This module is the `bounds` stage. It derives the smile's limits on level, step and staleness, and counts how often
history hit each.

The stage reads the daily and hourly smile fits, the quote ages and the volatility index. It writes the tables
`level_quantiles.csv`, `level_hits.csv`, `shape_quantiles.csv`, `step_quantiles.csv`, `staleness_gaps.csv` and
`staleness_drift.csv`, and `bounds.json`, into `results/`. It also holds the CSV helpers that the other stages use.

This module does not hold the quantile, step and gap functions. `opts.bounds` does. It does not fit the smile.
`opts.fits` does.
"""

import csv
import json

import numpy as np

from opts import bounds as B
from opts import io
from opts.common import CURRENCIES, HOUR_MS, RESULTS

FLOORS = (20, 25, 30, 35, 40, 45, 50)
CEILINGS = (100, 125, 150, 175, 200, 250, 300)
MINUTE_WINDOWS = (1, 5, 15, 30, 60)
HOUR_WINDOWS = (1, 4, 24)
GAP_LIMITS_S = (10, 30, 60, 120, 300, 600, 900, 1800, 3600)
# A daily fit whose root mean square error is over this many vol points is a market in motion within its window, and
# not a level. The stage drops such a fit.
MAX_FIT_RMSE = 10.0


def _num(v):
    """Returns `v` as a float, or unchanged when it is not a number."""
    try:
        return float(v)
    except ValueError:
        return v


def read_csv(path):
    """Returns the rows of a CSV file as dicts, with numbers as floats and everything else as text."""
    with path.open() as fh:
        return [{k: _num(v) for k, v in r.items()} for r in csv.DictReader(fh)]


def write_csv(path, rows):
    """Writes `rows`, a non-empty list of dicts with the same keys, as a CSV file at `path`."""
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)


def run(derived):
    """Derives the limits for each currency, writes the tables and `bounds.json`, and returns the results."""
    out, level_q, hits, shape_q, steps, stale, drift = {}, [], [], [], [], [], []
    for cur in CURRENCIES:
        daily = read_csv(derived / f"daily_{cur}.csv")
        good = [r for r in daily if r["rmse"] <= MAX_FIT_RMSE]
        hourly_fits = read_csv(derived / f"hourly_{cur}.csv")
        ages = read_csv(derived / f"ages_{cur}.csv")
        ts_h, open_h, close_h = io.dvol(cur, 3600)
        ts_m, open_m, close_m = io.dvol(cur, 60)

        series = {cls: np.array([r["atm"] for r in good if r["cls"] == cls]) for cls in ("weekly", "monthly")}
        series["dvol_hourly"] = close_h
        for name, x in series.items():
            level_q.append({"currency": cur, "series": name, "n": len(x)} | B.quantiles(x))
            lo_hits, hi_hits = B.level_hits(x, FLOORS, CEILINGS)
            hits += [{"currency": cur, "series": name, "bound": "floor", "value": f, "share": s} for f, s in lo_hits]
            hits += [{"currency": cur, "series": name, "bound": "ceiling", "value": c, "share": s} for c, s in hi_hits]
        for cls in ("weekly", "monthly"):
            for key in ("skew", "curv"):
                x = np.array([r[key] for r in good if r["cls"] == cls])
                shape_q.append({"currency": cur, "class": cls, "parameter": key, "n": len(x)} | B.quantiles(x))
        out[cur] = {"fits_dropped_for_rmse": len(daily) - len(good), "daily_fits": len(good)}

        # The index has one point a minute for some months and one point an hour for five years.
        for w, d in B.step_table(close_m, 1, MINUTE_WINDOWS, ts=ts_m, ts_step=60_000).items():
            steps.append({"currency": cur, "series": "dvol", "window_min": w, "source": "minute"} | d)
        for w, d in B.step_table(open_h, 1, HOUR_WINDOWS).items():
            steps.append({"currency": cur, "series": "dvol", "window_min": w * 60, "source": "hourly"} | d)

        # This measures the weekly class's hourly change, between the fits of one expiry in consecutive hours.
        by_exp = {}
        for r in hourly_fits:
            by_exp.setdefault(r["expiry_ms"], {})[int(r["ts_ms"])] = r
        wk, dv = [], []
        look = dict(zip(ts_h.tolist(), open_h.tolist()))
        for fits in by_exp.values():
            for t, r in fits.items():
                nxt = fits.get(t + HOUR_MS)
                if nxt and r["n"] >= 25 and nxt["n"] >= 25 and t in look and t + HOUR_MS in look:
                    wk.append(nxt["atm"] - r["atm"])
                    dv.append(look[t + HOUR_MS] - look[t])
        wk, dv = np.abs(wk), np.abs(dv)
        ratio = float(np.quantile(wk, 0.99) / np.quantile(dv, 0.99))
        steps.append({"currency": cur, "series": "weekly_atm", "window_min": 60, "source": "fits"} | B.quantiles(wk, (0.5, 0.9, 0.99, 0.999, 1.0)) | {"n": len(wk)})
        out[cur]["weekly_over_dvol_step_ratio_q99"] = ratio
        out[cur]["weekly_hourly_fit_pairs"] = len(wk)

        # This measures the ages of quotes on the tape, and the drift that an age allows.
        gaps = np.array([r["gap_s"] for r in ages])
        for lim, share, n in B.gap_table(gaps, GAP_LIMITS_S):
            stale.append({"currency": cur, "gap_limit_s": lim, "share_of_gaps_over": share, "gaps_over": n, "gaps": len(gaps)})
        gq = B.quantiles(gaps, (0.5, 0.9, 0.99, 0.999, 1.0))
        out[cur]["near_atm_gap_s"] = gq
        for w, d in B.step_table(close_m, 1, (1, 2, 5, 10, 15, 30, 60), ts=ts_m, ts_step=60_000).items():
            drift.append({"currency": cur, "age_min": w, "dvol_q99": d["q99"], "dvol_q99.9": d["q99.9"], "dvol_q99.99": d["q99.99"],
                          "weekly_q99": d["q99"] * ratio, "weekly_q99.9": d["q99.9"] * ratio, "weekly_q99.99": d["q99.99"] * ratio})
        mn = B.step_table(close_m, 1, MINUTE_WINDOWS, ts=ts_m, ts_step=60_000)
        out[cur]["step_per_minute_weekly_q99.99"] = mn[1]["q99.99"] * ratio
        out[cur]["step_per_hour_weekly_q99.9"] = float(np.quantile(wk, 0.999))
        out[cur]["level"] = {r["series"]: {k: r[k] for k in r if k.startswith("q")} for r in level_q if r["currency"] == cur}
    RESULTS.mkdir(exist_ok=True)
    for name, rows in (("level_quantiles", level_q), ("level_hits", hits), ("shape_quantiles", shape_q),
                       ("step_quantiles", steps), ("staleness_gaps", stale), ("staleness_drift", drift)):
        write_csv(RESULTS / f"{name}.csv", rows)
    (RESULTS / "bounds.json").write_text(json.dumps(out, indent=1))
    return out


def proposal_hits(derived, vals, bounds):
    """Returns one row for each proposed limit and currency, with the number of observations in which history went
    beyond it.
    """
    rows = []
    for cur, v in vals.items():
        daily = [r for r in read_csv(derived / f"daily_{cur}.csv") if r["rmse"] <= MAX_FIT_RMSE]
        levels = np.array([r["atm"] for r in daily] + list(io.dvol(cur, 3600)[2]))
        rows.append({"currency": cur, "bound": "level floor", "value": v["level_floor_pts"], "observations": len(levels),
                     "hits": int((levels < v["level_floor_pts"]).sum())})
        rows.append({"currency": cur, "bound": "level ceiling", "value": v["level_ceiling_pts"], "observations": len(levels),
                     "hits": int((levels > v["level_ceiling_pts"]).sum())})
        ratio = bounds[cur]["weekly_over_dvol_step_ratio_q99"]
        ts_m, _, close_m = io.dvol(cur, 60)
        d = B.changes(close_m, 1, ts_m, 60_000) * ratio
        rows.append({"currency": cur, "bound": "step per minute (index change times the weekly ratio)", "value": v["step_minute_pts"],
                     "observations": len(d), "hits": int((d > v["step_minute_pts"]).sum())})
        look = {}
        for r in read_csv(derived / f"hourly_{cur}.csv"):
            look.setdefault(r["expiry_ms"], {})[int(r["ts_ms"])] = r
        steps = [abs(f[t + HOUR_MS]["atm"] - r["atm"]) for f in look.values() for t, r in f.items()
                 if t + HOUR_MS in f and r["n"] >= 25 and f[t + HOUR_MS]["n"] >= 25]
        rows.append({"currency": cur, "bound": "step per hour (weekly fits)", "value": v["step_hour_pts"],
                     "observations": len(steps), "hits": int(sum(s > v["step_hour_pts"] for s in steps))})
        gaps = np.array([r["gap_s"] for r in read_csv(derived / f"ages_{cur}.csv")])
        rows.append({"currency": cur, "bound": "staleness (gaps between near-ATM weekly trades)", "value": v["staleness_ms"] / 1000,
                     "observations": len(gaps), "hits": int((gaps > v["staleness_ms"] / 1000).sum())})
    for r in rows:
        r["share"] = r["hits"] / r["observations"]
    return rows

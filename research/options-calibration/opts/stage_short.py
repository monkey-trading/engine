"""This module is the `shortvol` stage. It measures the daily series' ATM level by hours to expiry, its limits, and
the tails of the index's move.

The stage estimates the ATM level of each daily expiry in buckets of hours to expiry. It uses the trades that `load`
keeps, which are in buckets of up to 24 hours to expiry. It relates those levels to the 30-day volatility index, pools
the smile's shape, and measures the quote ages.

The stage then measures the index's move over each horizon in standard deviations of the quoted volatility, and derives
the price floors from those tails. It writes the `short_*.csv`, `jump_tails*.csv`, `quote_base.csv`,
`hour_profile.csv` and `tail_floors.csv` tables and `short.json` into `results/`. For each currency, it also writes
the estimates, the gaps and the hourly estimates as CSV files, and the moves of each horizon as an array, into the
derived directory.

This module does not hold the pure statistics. `opts.shortvol` does. It does not pull the trades. `opts.fetch` does.
"""

import json
from datetime import datetime, timezone
from functools import lru_cache

import numpy as np

from opts import bounds as B
from opts import io
from opts import shortvol as S
from opts.common import CURRENCIES, DAY_MS, HOUR_MS, RESULTS
from opts.fetch import SHORT_FIRST
from opts.smile import parse
from opts.stage_bounds import read_csv, write_csv

# Every daily series expires at this hour, in UTC.
EXPIRY_H = 8
# The fewest trades of one expiry in one bucket from which an ATM level is estimated.
MIN_TRADES = 8
# The horizons, in hours, of the tables of the index's move.
HORIZONS_H = {"hourly": 1, "daily": 24, "weekly": 168}
# The edges, in hours to expiry, of the one-hour buckets that the steps between hourly estimates use.
HOUR_STEP_EDGES = (0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0)


@lru_cache(maxsize=None)
def _parse(name):
    """Returns the result of `parse(name)`, and caches it."""
    return parse(name)


def daily_trades(ts, names, iv, idx, amt):
    """Returns the trades on the first 08:00 UTC expiry after each trade, as a dict of arrays, with the hours left as
    `tte_h`.

    The trades are those of the instruments that expire at that time. The arguments are the columns of a day's file.
    """
    keep, expiry, strike = [], [], []
    for i in range(len(ts)):
        p = _parse(names[i])
        if p is None:
            continue
        nxt = (int(ts[i]) // DAY_MS) * DAY_MS + EXPIRY_H * HOUR_MS
        if nxt <= ts[i]:
            nxt += DAY_MS
        if p[0] == nxt:
            keep.append(i)
            expiry.append(nxt)
            strike.append(p[1])
    k = np.array(keep, int)
    expiry = np.array(expiry, np.int64)
    return {"ts": ts[k], "expiry": expiry, "strike": np.array(strike), "iv": iv[k], "index": idx[k], "amount": amt[k],
            "tte_h": (expiry - ts[k]) / HOUR_MS}


def load(cur):
    """Returns every daily-series trade of a currency as a dict of arrays, with one row for each trade.

    The sample is each day's 12:00 to 14:00 window, for the days from `SHORT_FIRST`, and the six hours before 08:00.
    Each comes from its own file, so that a pull that also holds whole days gives the same trades.
    """
    short = {d: p for d, p in io.short_days(cur)}
    cols = {k: [] for k in ("ts", "expiry", "strike", "iv", "index", "amount", "tte_h")}

    def take(path, window=None):
        ts, names, iv, idx, amt = io.trades(path)
        if not len(ts):
            return
        d = daily_trades(ts, names, iv, idx, amt)
        keep = np.ones(len(d["ts"]), bool)
        if window is not None:
            keep = (d["ts"] >= window[0]) & (d["ts"] < window[1])
        for k in cols:
            cols[k].append(d[k][keep])

    for day, path in io.trades_days(cur):
        if day >= SHORT_FIRST:  # The sample is the two-hour windows of the days that the short pull covers, whatever a fuller pull holds.
            lo = int(day.timestamp() * 1000) + 12 * HOUR_MS
            take(path, (lo, lo + 2 * HOUR_MS))
    for path in short.values():
        take(path)
    return {k: np.concatenate(v) for k, v in cols.items()}


def estimates(t, edges, min_trades=MIN_TRADES, collect=None):
    """Returns one ATM estimate for each expiry and bucket of hours to expiry, as dicts.

    A dict has the level, the number of trades, the mean time and the index. The argument `edges` holds the bucket
    edges in hours. A group with fewer than `min_trades` trades, or that `S.atm_estimate` cannot use, has no estimate.

    The argument `collect` is a dict, or `None`. It receives the pooled-shape points of each estimate under `shape`,
    which are the bucket, the moneyness and the IV less the level. It receives the near-the-money trades under
    `near`, which are the expiry, the bucket and the time. It receives the buckets that have trades and no estimate
    under `unusable`, which are the expiry and the bucket. `near_atm_gaps` turns these into the gaps between trades.
    """
    e = np.array(edges)
    b = np.searchsorted(e, t["tte_h"], side="right") - 1
    ok = np.nonzero((b >= 0) & (b < len(e) - 1))[0]
    key = (t["expiry"][ok] // HOUR_MS) * 16 + b[ok]
    order = ok[np.argsort(key, kind="stable")]
    skey = np.sort(key)
    cuts = np.concatenate([[0], np.nonzero(np.diff(skey))[0] + 1, [len(skey)]])
    out = []
    for lo, hi in zip(cuts[:-1], cuts[1:]):
        sel = order[lo:hi]
        est = None
        if len(sel) >= min_trades:
            tt = t["tte_h"][sel] / 8760.0
            est = S.atm_estimate(t["strike"][sel], t["index"][sel], t["iv"][sel], tt, np.minimum(t["amount"][sel], 5.0) ** 0.5)
        if not est and collect is not None:
            collect.setdefault("unusable", []).append((int(t["expiry"][sel[0]]), int(b[sel[0]])))  # There are trades, but no level to say which are near the money.
        if est:
            i = sel[0]
            last = sel[np.argmax(t["ts"][sel])]
            if collect is not None:
                m = np.log(t["strike"][sel] / t["index"][sel]) / (est[0] / 100.0 * np.sqrt(tt))
                collect.setdefault("shape", []).append((int(b[i]), m, t["iv"][sel] - est[0]))
                collect.setdefault("near", []).extend((int(t["expiry"][i]), int(b[i]), int(x)) for x in t["ts"][sel][np.abs(m) <= 1.0])
            out.append({"expiry_ms": int(t["expiry"][i]), "bucket": int(b[i]), "atm": est[0], "n": len(sel), "n_near": est[1],
                        "tte_h": float(np.mean(t["tte_h"][sel])), "ts_ms": int(np.mean(t["ts"][sel])),
                        "spot": float(np.median(t["index"][sel])), "ts_end": int(t["ts"][last]), "spot_end": float(t["index"][last]),
                        "tte_end_h": float(t["tte_h"][last])})
    return out


def near_atm_gaps(near, unusable, last_bucket=4):
    """Returns `([(bucket of the earlier trade, gap)], the number of gaps across an unusable bucket)`.

    A gap is the time in seconds between two consecutive near-the-money trades of one expiry, in the buckets up to
    `last_bucket`, including across the edges of the buckets. The argument `near` holds rows of `(expiry, bucket, time
    in ms)`. The argument `unusable` holds rows of `(expiry, bucket)`, for the buckets with trades and no level. The
    trades in such a bucket may be near the money, so the function cannot tell whether a gap across it is a real gap.
    It counts that gap apart and leaves it out of the list.
    """
    pts, holes = {}, {}
    for e, b, ts in near:
        if b <= last_bucket:
            pts.setdefault(e, []).append((ts, b))
    for e, b in unusable:
        holes.setdefault(e, set()).add(b)
    gaps, unscored = [], 0
    for e, p in pts.items():
        p.sort()
        for (t0, b0), (t1, b1) in zip(p, p[1:]):
            if any(min(b0, b1) < h < max(b0, b1) for h in holes.get(e, ())):
                unscored += 1
            else:
                gaps.append((b0, (t1 - t0) / 1000.0))
    return gaps, unscored


def write_derived(path, rows):
    """Writes `rows` as a CSV file at `path`, and creates the directory if needed."""
    path.parent.mkdir(parents=True, exist_ok=True)
    write_csv(path, rows)


def hour_floor(ms_):
    """Returns `ms_`, a time in milliseconds, rounded down to the start of its hour."""
    return int(ms_ // HOUR_MS * HOUR_MS)


def attach(rows, cur):
    """Adds the volatility index at each estimate's hour, as `dvol`, and at the hour of its last trade, as
    `dvol_end`.
    """
    ts, op, _ = io.dvol(cur, 3600)
    look = dict(zip(ts.tolist(), op.tolist()))
    for r in rows:
        r["dvol"] = look.get(hour_floor(r["ts_ms"]), float("nan"))
        r["dvol_end"] = look.get(hour_floor(r["ts_end"]), float("nan"))
    return rows


def level_rows(cur, rows):
    """Returns one row for each bucket with at least 20 estimates.

    A row has the quantiles of the ATM level and of its ratio to the volatility index.
    """
    out = []
    for b in range(len(S.BUCKETS_H) - 1):
        x = [r for r in rows if r["bucket"] == b]
        if len(x) < 20:
            continue
        atm = np.array([r["atm"] for r in x])
        ratio = np.array([r["atm"] / r["dvol"] for r in x if np.isfinite(r["dvol"])])
        out.append({"currency": cur, "from_h": S.BUCKETS_H[b], "to_h": S.BUCKETS_H[b + 1], "n": len(x)}
                   | {f"atm_{k}": v for k, v in B.quantiles(atm, (0.001, 0.01, 0.05, 0.5, 0.95, 0.99, 0.999)).items()}
                   | {f"ratio_{k}": v for k, v in B.quantiles(ratio, (0.05, 0.5, 0.95)).items()})
    return out


def _weekly_ratio(cur):
    """Returns the median weekly ATM level over the volatility index, and the number of days that it uses.

    The level is the weekly class's daily fit, for the fits from `SHORT_FIRST` that have an error of at most 10 vol
    points. The function divides it by the volatility index at 13:00 UTC, the middle of the daily window.
    """
    p = io.RAW.parent / "derived" / f"daily_{cur}.csv"
    ts, op, _ = io.dvol(cur, 3600)
    look = dict(zip(ts.tolist(), op.tolist()))
    r = []
    for row in read_csv(p):
        if row["cls"] == "weekly" and row["rmse"] <= 10.0 and row["date"] >= f"{SHORT_FIRST:%Y-%m-%d}":
            d = int(datetime.strptime(row["date"], "%Y-%m-%d").replace(tzinfo=timezone.utc).timestamp() * 1000) + 13 * HOUR_MS
            if look.get(d):
                r.append(row["atm"] / look[d])
    return float(np.median(r)), len(r)


CORE = 0.6745  # The median of the absolute value of a standard normal variable.


def hourly_implied(est):
    """Returns the median ratio of the daily series' ATM level to the volatility index, by UTC hour.

    The ratio is for the last hours before 08:00. The function uses only the estimates in the first five buckets, and
    only the hours with at least 20 estimates.
    """
    implied = {}
    for r in est:
        if r["bucket"] <= 4 and np.isfinite(r["dvol"]):
            implied.setdefault(int(r["ts_ms"] // HOUR_MS % 24), []).append(r["atm"] / r["dvol"])
    return {h: float(np.median(v)) for h, v in implied.items() if len(v) >= 20}


def utc_year(ms):
    """Returns the UTC calendar year of each timestamp in `ms`, which is in milliseconds."""
    return np.asarray(ms, np.int64).astype("datetime64[ms]").astype("datetime64[Y]").astype(int) + 1970


def year_rows(cur, name, years, z, ks=(1.0, 2.0, 3.0)):
    """Returns the share of moves beyond each `k` on each side, by the calendar year of the move's first hour.

    A year with fewer than 500 moves has no rows.
    """
    out = []
    for y in sorted(set(years.tolist())):
        sel = z[years == y]
        if len(sel) >= 500:
            out += [{"currency": cur, "horizon": name, "year": int(y)} | r for r in S.tail_table(sel, ks)]
    return out


def tails(cur, derived):
    """Returns `(rows, ratios, info, by_year)` for the index's move over each horizon, in standard deviations of the
    quoted volatility.

    The moves come from the hourly series. The quoted volatility is the volatility index times a ratio, chosen so that
    the median absolute move is the normal's. The core of the distribution is therefore a normal's by construction,
    and the tables show what is left in the tails. For the hourly horizon, the ratio is that of the UTC hour of the
    hour moved, which gives 24 ratios. The function also saves each horizon's moves as an array in `derived`.
    """
    hours, ret, d = io.hour_series(cur)
    hod = ((hours // HOUR_MS) % 24).astype(int)
    rows, info, ratios, by_year = [], {}, {}, []
    for name, h in HORIZONS_H.items():
        sums, idx = S.windows_sum(ret, h)
        vol = d[idx] / 100.0 * np.sqrt(h / 8760.0)  # The index at the window's first hour, scaled to the window. The index is a 30-day measure.
        ok = np.isfinite(vol) & (vol > 0)
        unit = sums[ok] / vol[ok]
        if name == "hourly":
            h_of = hod[idx][ok]
            rho = np.array([float(np.median(np.abs(unit[h_of == i])) / CORE) for i in range(24)])
            z = unit / rho[h_of]
            ratios[name] = rho.tolist()
        else:
            rho = float(np.median(np.abs(unit)) / CORE)
            z = unit / rho
            ratios[name] = rho
        np.save(derived / f"z_{cur}_{name}.npy", z.astype(np.float32))
        years = utc_year(hours[idx][ok])
        by_year += year_rows(cur, name, years, z)
        info[name] = {"n": int(ok.sum()), "n_independent": int(ok.sum() // h), "rms_z": float(np.sqrt(np.mean(z ** 2))),
                      "mult_q99": S.vol_multiplier(z, 0.99), "mult_q999": S.vol_multiplier(z, 0.999)}
        for r in S.tail_table(z):
            rows.append({"currency": cur, "horizon": name, "horizon_h": h} | r)
    return rows, ratios, info, by_year


def direct_tails(cur, rows, kappa, core_by_hour):
    """Returns `({bucket: z}, {bucket: log likelihoods})` for the daily series' last hours.

    The forecast is made from what was known when the last trade of the bucket was done. The move `z` is the log move
    of the index from that trade to the 30-minute average at 08:00. It is divided by the level that the bucket's trades
    quoted, times `kappa`, scaled to the time left less two thirds of the window. The value `kappa` is the core over
    the implied level. The argument `core_by_hour` is the core ratio of each hour.

    The function skips an estimate in a bucket above 4, or with no volatility index at its last trade's hour. It also
    skips an estimate when any of the 30 minutes of closes before the expiry is missing.

    The log likelihoods are those of each observation under two bases, as an array of two columns. The first base is
    that level. The second base is the volatility index at that hour, times the core ratio of the hour.
    """
    ts_s, hi, lo, close = io.index_minutes(f"{cur}-USD")
    look = dict(zip(ts_s.tolist(), close.tolist()))
    z, ll = {}, {}
    for r in rows:
        if r["bucket"] > 4 or not np.isfinite(r["dvol_end"]):
            continue
        exp_s = r["expiry_ms"] // 1000
        mins = [look.get(exp_s - 60 * i) for i in range(1, 31)]
        if any(m is None for m in mins):
            continue
        tau = max(r["tte_end_h"] / 8760.0 - 2 * (0.5 / 8760.0) / 3.0, 1e-12)
        move = np.log(np.mean(mins) / r["spot_end"])
        s_iv = kappa * r["atm"] / 100.0 * np.sqrt(tau)
        s_dv = core_by_hour[int(r["ts_end"] // HOUR_MS % 24)] * r["dvol_end"] / 100.0 * np.sqrt(tau)
        z.setdefault(r["bucket"], []).append(move / s_iv)
        ll.setdefault(r["bucket"], []).append((-np.log(s_iv) - 0.5 * (move / s_iv) ** 2, -np.log(s_dv) - 0.5 * (move / s_dv) ** 2))
    return z, {b: np.array(v) for b, v in ll.items()}


GAP_LIMITS_S = (30, 60, 120, 300, 600, 900, 1800)


def run(derived):
    """Derives every short-dated table for each currency, writes them and `short.json`, and returns the results."""
    out, level_q, shape_q, kind_shape, gap_rows, step_rows, tail_rows, prof_rows, floor_rows, direct_rows, base_rows, year_tail_rows = {}, [], [], [], [], [], [], [], [], [], [], []
    for cur in CURRENCIES:
        t = load(cur)
        collect = {}
        est = attach(estimates(t, S.BUCKETS_H, collect=collect), cur)
        write_derived(derived / f"short_{cur}.csv", est)
        level_q += level_rows(cur, est)
        o = out.setdefault(cur, {"trades": int(len(t["ts"])), "estimates": len(est)})
        # This pools the shape that the smile takes in the last hours, over days.
        for b in range(len(S.BUCKETS_H) - 1):
            pts = [(m, d) for bb, m, d in collect["shape"] if bb == b]
            if len(pts) >= 20:
                sk, cv, n = S.pooled_shape(np.concatenate([p[0] for p in pts]), np.concatenate([p[1] for p in pts]))
                shape_q.append({"currency": cur, "from_h": S.BUCKETS_H[b], "to_h": S.BUCKETS_H[b + 1], "skew": sk, "curv": cv, "n": n})
        for kind, bs in (("hourly", (0, 1, 2)), ("daily", (7,))):
            pts = [(m, d) for bb, m, d in collect["shape"] if bb in bs]
            sk, cv, n = S.pooled_shape(np.concatenate([p[0] for p in pts]), np.concatenate([p[1] for p in pts]))
            kind_shape.append({"currency": cur, "kind": kind, "skew": sk, "curv": cv, "n": n})
        wk = {r["parameter"]: r["q50"] for r in read_csv(RESULTS / "shape_quantiles.csv") if r["currency"] == cur and r["class"] == "weekly"}
        kind_shape.append({"currency": cur, "kind": "weekly", "skew": wk["skew"], "curv": wk["curv"], "n": 0})
        # This measures the ages of the quotes on the tape.
        gap_list, unscored = near_atm_gaps(collect.get("near", []), collect.get("unusable", []))
        write_derived(derived / f"short_gaps_{cur}.csv", [{"bucket": b, "gap_s": g} for b, g in gap_list])
        gaps = np.array([g for b, g in gap_list])
        for lim, share, n in B.gap_table(gaps, GAP_LIMITS_S):
            gap_rows.append({"currency": cur, "gap_limit_s": lim, "share_of_gaps_over": share, "gaps_over": n, "gaps": len(gaps), "gaps_across_unusable_buckets": unscored})
        # This measures the steps between hourly estimates of the same expiry.
        est1 = estimates(t, HOUR_STEP_EDGES)
        write_derived(derived / f"short_hourly_{cur}.csv", est1)
        by = {}
        for r in est1:
            by.setdefault(r["expiry_ms"], {})[r["bucket"]] = r
        ts_h, open_h, _ = io.dvol(cur, 3600)
        look = dict(zip(ts_h.tolist(), open_h.tolist()))
        d_atm, d_dvol = [], []
        for f in by.values():
            for b, r in f.items():
                nxt = f.get(b - 1)  # The estimate of the bucket one hour closer to expiry.
                if nxt and hour_floor(r["ts_ms"]) in look and hour_floor(nxt["ts_ms"]) in look:
                    d_atm.append(nxt["atm"] - r["atm"])
                    d_dvol.append(look[hour_floor(nxt["ts_ms"])] - look[hour_floor(r["ts_ms"])])
        da, dd = np.abs(d_atm), np.abs(d_dvol)
        ratio = float(np.quantile(da, 0.99) / np.quantile(dd, 0.99))
        step_rows.append({"currency": cur, "pairs": len(da), "atm_hour_q50": float(np.quantile(da, 0.5)), "atm_hour_q99": float(np.quantile(da, 0.99)),
                          "atm_hour_q99.9": float(np.quantile(da, 0.999)), "atm_hour_max": float(da.max()),
                          "dvol_hour_q99": float(np.quantile(dd, 0.99)), "ratio_q99": ratio})
        o["iv_step_per_hour"] = {"q99": float(np.quantile(da, 0.99)), "q99.9": float(np.quantile(da, 0.999)), "dvol_q99": float(np.quantile(dd, 0.99))}
        # The volatility that the house quotes is the index times a ratio fixed by the realised core. Also measured is
        # how far the series' own level sits above it.
        rows, ratios, info, by_year = tails(cur, derived)
        tail_rows += rows
        year_tail_rows += by_year
        imp_h = hourly_implied(est)
        imp = {"hourly": float(np.mean(list(imp_h.values()))),
               "daily": float(np.median([r["atm"] / r["dvol"] for r in est if r["bucket"] == 7 and np.isfinite(r["dvol"])])),
               "weekly": _weekly_ratio(cur)[0]}
        core_mean = {"hourly": float(np.sqrt(np.mean(np.square(ratios["hourly"])))), "daily": ratios["daily"], "weekly": ratios["weekly"]}
        hours_seen = sorted(imp_h)
        kappa = float(np.median([ratios["hourly"][h] / imp_h[h] for h in hours_seen]))
        o["ratios"] = core_mean
        o["ratios_by_hour"] = ratios["hourly"]
        o["core_over_index_matched_hours"] = float(np.mean([ratios["hourly"][h] for h in hours_seen]))
        o["implied_ratios"] = imp
        o["core_over_implied"] = {"hourly": kappa, "daily": core_mean["daily"] / imp["daily"], "weekly": core_mean["weekly"] / imp["weekly"]}
        o["tails"] = info
        for name, x in info.items():
            x["core_over_implied"] = o["core_over_implied"][name]
        # The same test on the quotes themselves, with each estimate's own level against the 08:00 average.
        dz, dll = direct_tails(cur, est, kappa, ratios["hourly"])
        for b, z in sorted(dz.items()):
            if len(z) >= 30:
                for r in S.tail_table(z, (1.0, 1.5, 2.0, 2.5)):
                    direct_rows.append({"currency": cur, "from_h": S.BUCKETS_H[b], "to_h": S.BUCKETS_H[b + 1], "rms_z": float(np.sqrt(np.mean(np.square(z)))), **r})
                diff = dll[b][:, 0] - dll[b][:, 1]
                base_rows.append({"currency": cur, "from_h": S.BUCKETS_H[b], "to_h": S.BUCKETS_H[b + 1], "n": len(diff),
                                  "loglik_series_level": float(dll[b][:, 0].mean()), "loglik_index_ratio": float(dll[b][:, 1].mean()),
                                  "series_better_by": float(diff.mean()), "se": float(diff.std() / np.sqrt(len(diff)))})
        # This is the factor of each hour of the day.
        o["hour_profile"] = [x / core_mean["hourly"] for x in ratios["hourly"]]
        prof_rows += [{"currency": cur, "utc_hour": h, "core_over_dvol": ratios["hourly"][h], "implied_over_dvol": imp_h.get(h, ""),
                       "factor": o["hour_profile"][h]} for h in range(24)]
        # This derives the price floors by distance from each horizon's tails.
        for name in HORIZONS_H:
            tab = [r for r in rows if r["horizon"] == name]
            up, down = S.tail_floors(tab, "up"), S.tail_floors(tab, "down")
            for (k, fu), (_, fd) in zip(up, down):
                floor_rows.append({"currency": cur, "horizon": name, "k": k, "floor_up": fu, "floor_down": fd})
        # This records the quantiles and the number of the levels that the limits are set on.
        atm_all = np.array([r["atm"] for r in est if r["bucket"] <= 4])
        o["level_q"] = B.quantiles(atm_all, (0.0, 0.001, 0.01, 0.5, 0.99, 0.999, 1.0))
        o["short_atm_obs"] = int(len(atm_all))
    RESULTS.mkdir(exist_ok=True)
    for name, rows in (("short_levels", level_q), ("short_shape", shape_q), ("short_shape_by_kind", kind_shape), ("short_gaps", gap_rows), ("short_steps", step_rows),
                       ("jump_tails", tail_rows), ("jump_tails_by_year", year_tail_rows), ("jump_tails_direct", direct_rows), ("quote_base", base_rows),
                       ("hour_profile", prof_rows), ("tail_floors", floor_rows)):
        write_csv(RESULTS / f"{name}.csv", rows)
    (RESULTS / "short.json").write_text(json.dumps(out, indent=1))
    return out

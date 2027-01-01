"""Runs the study's stages. Each stage reads committed data and the results of earlier stages, and writes `results/`.

`run.py` calls the functions named `stage_<name>`. The other functions in this module are the helpers of those
stages.

The module does not simulate a single stop, build a track or format a table. `sim.py`, `tracks.py` and `report.py`
do those.
"""

import csv

import numpy as np

from gstops import caps, gaps, inputs, io, premium, sim, stops, tracks
from gstops.common import FUTURES, MIX, SHARES, genesis, launch_markets

CONTINUOUS = ("crypto",)  # The asset classes that never close, so they have no gap-timed entries.


def stage_gaps() -> None:
    """Writes the closure gaps, the tail ratios, the roll flags and the intraday jumps.

    The files are `gaps.csv`, `tail_ratio.csv`, `roll_flags.csv` and `jumps.csv`.
    """
    hourly = tracks.hourly_tracks()
    daily = inputs.share_tracks()
    rows = gaps.hourly_table([t for t in hourly if t.symbol not in SHARES]) + gaps.share_table(daily)
    io.write_rows("gaps.csv", rows)
    dates, symbols, x = gaps.load_daily()
    tail = []
    for t in hourly:
        if t.symbol in SHARES:
            continue
        for cls, v in gaps.tail_ratio(dates, symbols, x, t.symbol).items():
            tail.append({"symbol": t.symbol, "class": cls} | v)
    tail += [{"symbol": t.symbol, "class": "closure"} | gaps.share_tail_ratio(t) for t in daily]
    io.write_rows("tail_ratio.csv", tail)
    io.write_rows("roll_flags.csv", [{"symbol": t.symbol, "date": str(t.stamp[k].date()), "kind": t.kind[k], "gap_bps": a * 1e4, "replaced_by_bps": b * 1e4}
                                     for t in hourly for k, (a, b) in sorted(t.replaced.items())])
    jump = []
    for t in hourly:
        flags = sim.jump_steps(t)
        rng = np.where(t.is_open, t.high - t.low, np.nan)
        move = np.where(t.is_open & (t.reopen < 0), np.abs(t.close - t.open), np.nan)
        jump.append({"symbol": t.symbol, "open_hours": int(t.is_open.sum()), "median_range_bps": float(np.nanmedian(rng) * 1e4),
                     "jump_hours": int(flags.sum()), "jump_hours_per_year": float(flags.sum() / (len(t.t) / 24 / 365.25)),
                     "q999_hour_move_bps": float(np.nanquantile(move, 0.999) * 1e4), "max_hour_range_bps": float(np.nanmax(rng) * 1e4)})
    io.write_rows("jumps.csv", jump)


def stage_stops() -> None:
    """Writes the trigger rates and shortfalls of stops for each market, and for the pooled groups of markets.

    Each market gets its hourly `all` rows. A market that is neither a crypto market nor a share also gets its
    hourly `gap` rows. The pooled groups are the shares' daily tracks, with the `gap` and `earnings` modes, and the fx, index
    and commodity hourly tracks, with the `gap` mode. A pooled group uses the distances `Z` times each market's own
    closure-gap sigma. The files are `stops.csv` and `gap_sigma.csv`.
    """
    rows = []
    for t in tracks.hourly_tracks():
        modes = ["all"] + ([] if t.asset_class in CONTINUOUS or t.symbol in SHARES else ["gap"])
        for mode in modes:
            for side in ("long", "short"):
                agg = stops.aggregate(t, mode, side)
                if agg is not None:
                    rows += stops.rows(t.symbol, "hourly", mode, side, agg)
    daily = inputs.share_tracks()
    hourly = [t for t in tracks.hourly_tracks() if t.asset_class in POOLED_CLASSES]
    groups = {"SHARES": daily} | {c: [t for t in hourly if t.asset_class == c] for c in POOLED_CLASSES}
    sigma = {t.symbol: gap_sigma(t) for ts in groups.values() for t in ts}
    for group, members in groups.items():
        for mode in ("gap", "earnings") if group == "SHARES" else ("gap",):
            for side in ("long", "short"):
                pooled = [stops.aggregate(t, mode, side, distances=Z * sigma[t.symbol], scale=sigma[t.symbol]) for t in members]
                rows += stops.rows(group, "pooled", mode, side, stops.pool([a for a in pooled if a is not None]), Z)
    io.write_rows("stops.csv", rows)
    io.write_rows("gap_sigma.csv", [{"symbol": s, "sigma_gap_bps": v * 1e4} for s, v in sigma.items()])


Z = np.array([0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0])  # The pooled distances, in standard deviations of each market's own closure gap.


POOLED_CLASSES = ("fx", "index", "commodity")  # The asset classes whose hourly gap-timed stops are pooled.


def gap_sigma(t) -> float:
    """Returns the standard deviation of a market's closure gaps in log terms.

    A daily break is not a closure. Earnings releases are included.
    """
    return float(np.std([t.open[k] - t.close[t.reopen[k]] for k in np.flatnonzero(t.reopen >= 0) if t.kind[k] != "break"]))


def pooled_curve(index: dict, mode: str, group: str, sigma: float, spread: float) -> tuple[np.ndarray, np.ndarray]:
    """Returns a market's premium curve in bps and its trigger chance, over the distance grid.

    Both come from the pooled curve of the market's group, which is in units of the members' closure-gap sigma.
    At a distance `d`, the cost is `sigma` times the larger `boot90_bps` of the two sides, read at `d / sigma`, plus the closing spread.
    The value `boot90_bps` is the 90th percentile of `E[shortfall | trigger]` over resamples of the weeks.
    The function interpolates in log distance. A distance outside the pooled grid has an unpriced cost and a
    chance of 0. The cost is also unpriced where fewer than two priced points of the pooled grid surround
    `d / sigma`.
    """
    by_side = index[(group, "pooled", mode)]
    cost = np.full(len(sim.DISTANCES), np.nan)
    chance = np.zeros(len(sim.DISTANCES))
    z_grid = np.array([sorted(s.keys()) for s in by_side.values()][0])
    for i, d in enumerate(sim.DISTANCES):
        z = d / sigma
        if z < z_grid[0] or z > z_grid[-1]:
            continue
        vals, ps = [], []
        for side in by_side.values():
            y = np.array([side[zz]["boot90_bps"] for zz in z_grid])
            ok = np.isfinite(y)
            ps.append(float(np.interp(np.log(z), np.log(z_grid), [side[zz]["trigger_share"] for zz in z_grid])))
            if ok.sum() >= 2 and z >= z_grid[ok][0] and z <= z_grid[ok][-1]:
                vals.append(float(np.interp(np.log(z), np.log(z_grid[ok]), y[ok])))
        chance[i] = max(ps)
        if vals:
            cost[i] = max(vals) * sigma + spread
    return cost, chance


def curves_for(symbol: str, group: str, index: dict, spread: float, sigma: float | None = None) -> dict[str, np.ndarray]:
    """Returns the curves that a market has, in bps over the grid, each with its trigger chance as `<name>_p`.

    The curve `average` is for random entries. The curve `gap` is for entries timed to a closure, and a market in a
    pooled class or a share has it. A share also has the curve `earnings`. Any other market has only `average`.
    """
    by_side = index[(symbol, "hourly", "all")]
    out = {"average": premium.premium_curve(by_side, spread), "average_p": premium.trigger_curve(by_side)}
    if group == "SHARES":
        out["gap"], out["gap_p"] = pooled_curve(index, "gap", group, sigma, spread)
        out["earnings"], out["earnings_p"] = pooled_curve(index, "earnings", group, sigma, spread)
    elif group in POOLED_CLASSES:
        out["gap"], out["gap_p"] = pooled_curve(index, "gap", group, sigma, spread)
    return out


def load(curve, kappa: float, spread: float):
    """Returns a premium curve with the tail ratio `kappa` on its shortfall part.

    The closing spread is not multiplied, because it is a fact and not an estimate.
    """
    return kappa * (np.asarray(curve) - spread) + spread


SHARES_OF_DISTANCE = (0.15, 0.20, 0.25, premium.SHARE_OF_DISTANCE, 0.50)
FALLBACK_SHARES = (0.5, 0.75, 1.0)    # The shares of the distance that `proposed_row` tries in turn for a market with no priced distance within a third.
SELECTION = 0.25                      # The share of stops that are timed to a gap, in the proposal.
SELECTIONS = (0.0, 0.10, SELECTION, 0.50, 1.0)


def selected(curves: dict, selection: float) -> np.ndarray:
    """Returns the mix of the random-entry and gap-timed premiums, spread included.

    The result is the random-entry premium alone when there is no gap curve.
    """
    if "gap" not in curves:
        return curves["average"]
    return premium.mixture(curves["average"], curves["average_p"], curves["gap"], curves["gap_p"], selection)


def loaded_curves(curves: dict, kappa: float, spread: float, group: str) -> dict:
    """Returns the curves with the tail ratio on the parts that the hourly window supplies.

    Those parts are the random-entry curve and the gap-timed curves. The gap-timed curves of the shares are an
    exception. They come from the daily history from 2016, which is the long history that the ratio describes, so
    the function leaves them unchanged.
    """
    gap_kappa = 1.0 if group == "SHARES" else kappa
    out = {"average": load(curves["average"], kappa, spread), "average_p": curves["average_p"]}
    for name in ("gap", "earnings"):
        if name in curves:
            out[name], out[f"{name}_p"] = load(curves[name], gap_kappa, spread), curves[f"{name}_p"]
    return out


def market_premium(m: dict, loaded: np.ndarray, share: float, lc: dict) -> dict:
    """Returns a market's minimum distance and premium, and what that premium does at the distances that the data prices.

    The argument `lc` holds the market's loaded curves. The function returns an empty dictionary when no distance
    at or above the market's minimum level distance has a priced premium within `share` of the distance.
    """
    at = premium.minimum_distance(loaded, share, m["min_level_distance_bps"] / 1e4)
    if at is None:
        return {}
    over = premium.over_charge(loaded, at)
    top = premium.maximum_distance(loaded, at)
    wider = [j for j in range(at + 1, len(sim.DISTANCES)) if np.isfinite(over[j])]
    return {"min_distance_bps": sim.DISTANCES[at] * 1e4, "premium_bps": float(loaded[at]),
            "premium_share_of_distance": float(loaded[at] / 1e4 / sim.DISTANCES[at]),
            "max_distance_bps": sim.DISTANCES[top] * 1e4,
            "priced_wider_distances": len(wider),
            "overcharge_at_next": float(over[wider[0]]) if wider else np.nan,
            "worst_undercharge": float(min([over[j] for j in wider], default=np.nan)),
            "worst_overcharge": float(max([over[j] for j in wider], default=np.nan)),
            "average_bps": float(lc["average"][at]),
            "gap_timed_bps": float(lc["gap"][at]) if "gap" in lc else np.nan,
            "earnings_timed_bps": float(lc["earnings"][at]) if "earnings" in lc else np.nan}


def proposed_row(m: dict, loaded: np.ndarray, lc: dict) -> dict:
    """Returns the row that a market proposes, with the `share_used` of the distance.

    The share is a third of the distance. When no distance meets it, the function tries the shares of
    `FALLBACK_SHARES` in turn. It returns an empty dictionary when none has a priced distance.
    """
    for share in (premium.SHARE_OF_DISTANCE, *FALLBACK_SHARES):
        row = market_premium(m, loaded, share, lc)
        if row:
            return {"share_used": share} | row
    return {}


def build_premium(index: dict, tail: list[dict], sigma: dict) -> dict[str, list[dict]]:
    """Returns the rows of every premium file, from the indexed `stops.csv` rows, the tail ratios and the sigmas.

    The keys are `curves`, `summary`, `sensitivity` and `selection`. Each holds one row for each market, or for
    each market and distance, share of distance or share of gap-timed stops.
    """
    markets = launch_markets()
    spread = inputs.spreads_bps(markets)
    out = {"curves": [], "summary": [], "sensitivity": [], "selection": []}
    for m in markets:
        s = m["symbol"]
        group = "SHARES" if s in SHARES else m["asset_class"]
        k = inputs.kappa({r["class"]: r for r in tail if r["symbol"] == s})
        curves = curves_for(s, group, index, spread[s], sigma.get(s))
        lc = loaded_curves(curves, k, spread[s], group)
        loaded = selected(lc, SELECTION)
        for i, d in enumerate(sim.DISTANCES):
            out["curves"].append({"symbol": s, "distance_bps": d * 1e4} | {f"{n}_bps": float(c[i]) for n, c in curves.items()} | {"loaded_bps": float(loaded[i])})
        base = {"symbol": s, "asset_class": m["asset_class"], "kappa": k, "closing_spread_bps": spread[s], "level_floor_bps": m["min_level_distance_bps"]}
        for sel in SELECTIONS:
            out["selection"].append(base | {"gap_timed_share": sel} | market_premium(m, selected(lc, sel), premium.SHARE_OF_DISTANCE, lc))
        for share in SHARES_OF_DISTANCE:
            out["sensitivity"].append(base | {"share_of_distance": share} | market_premium(m, loaded, share, lc))
        out["summary"].append(base | proposed_row(m, loaded, lc))
    return out


def stage_premium() -> None:
    """Writes `premium_curves.csv`, `premium.csv`, `premium_sensitivity.csv` and `premium_selection.csv`."""
    index = premium.index_rows(io.read_rows("stops.csv"))
    sigma = {r["symbol"]: r["sigma_gap_bps"] / 1e4 for r in io.read_rows("gap_sigma.csv")}
    built = build_premium(index, io.read_rows("tail_ratio.csv"), sigma)
    io.write_rows("premium_curves.csv", built["curves"])
    io.write_rows("premium.csv", built["summary"])
    io.write_rows("premium_sensitivity.csv", built["sensitivity"])
    io.write_rows("premium_selection.csv", built["selection"])


HOLDS = (1.0, 2.0, 10.0)   # The numbers of days, besides the proposal's five, that a random entry is held.


def stage_hold() -> None:
    """Writes `premium_hold.csv`, the premium and minimum distance for several holds of random entries.

    The holds are the proposal's hold, `sim.HOLD_DAYS`, and each number of days in `HOLDS`.

    The gap-timed costs end at a reopening, so they do not depend on the hold. The function reuses the pooled
    rows of `stops.csv`. It sets `sim.HOLD_DAYS` for each hold and restores it afterwards.
    """
    sigma = {r["symbol"]: r["sigma_gap_bps"] / 1e4 for r in io.read_rows("gap_sigma.csv")}
    tail = io.read_rows("tail_ratio.csv")
    pooled = [r for r in io.read_rows("stops.csv") if r["source"] == "pooled"]
    tracks_ = tracks.hourly_tracks()
    rows = [{"hold_days": sim.HOLD_DAYS, "symbol": r["symbol"], "min_distance_bps": r.get("min_distance_bps"), "premium_bps": r.get("premium_bps")}
            for r in io.read_rows("premium.csv")]
    kept = sim.HOLD_DAYS
    try:
        for hold in HOLDS:
            sim.HOLD_DAYS = hold
            new = []
            for t in tracks_:
                for side in ("long", "short"):
                    agg = stops.aggregate(t, "all", side)
                    if agg is not None:
                        new += stops.rows(t.symbol, "hourly", "all", side, agg)
            built = build_premium(premium.index_rows(pooled + new), tail, sigma)
            rows += [{"hold_days": hold, "symbol": r["symbol"], "min_distance_bps": r.get("min_distance_bps"), "premium_bps": r.get("premium_bps")} for r in built["summary"]]
    finally:
        sim.HOLD_DAYS = kept
    io.write_rows("premium_hold.csv", rows)


STRESS_QUANTILES = {1: 0.98, 2: 0.995}   # The quantile of open-step ranges that stands for each stress level. The launch-caps study chooses level 1's trigger so that its flow-weighted fire rate is under 2% of open hours. Level 2's utilisation trigger in the launch genesis is higher than level 1's.


def stress_mask(quantile: float):
    """Returns a function that selects the entries that follow a fast move, which is where the engine's stress levels act.

    An entry is selected when its step, or one of the three steps before it, has a range at or above the
    `quantile` of the market's open-step ranges.
    """
    def mask(track, entries):
        rng = np.where(track.is_open, track.high - track.low, np.nan)
        trailing = np.nanmax(np.stack([np.roll(np.nan_to_num(rng, nan=0.0), k) for k in range(4)]), axis=0)
        return trailing[entries] >= np.nanquantile(rng, quantile)
    return mask


def point_curve(track, mask_fn, spread_bps: float) -> tuple[np.ndarray, int]:
    """Returns `E[shortfall | trigger]` plus the closing spread, in bps over the grid, and the number of entries.

    The curve is the dearer of the two sides, for the `all` entries that `mask_fn` selects. It is NaN at a distance
    where neither side has `stops.MIN_TRIGGERS` triggers. The function does not bootstrap.
    """
    best = np.full(len(sim.DISTANCES), np.nan)
    n = 0
    for side in ("long", "short"):
        a = stops.aggregate(track, "all", side, mask_fn=mask_fn)
        trig, short, _ = a.totals()
        n = int(a.n_entries.sum())
        est = np.where(trig >= stops.MIN_TRIGGERS, stops.es_given_trig(short, trig) * 1e4 + spread_bps, np.nan)
        best = np.fmax(best, est)
    return best, n


def proposed_maxima() -> dict:
    """Returns each market's proposed maximum distance in bps, read from `slope.csv`."""
    return {r["symbol"]: r["max_distance_bps"] for r in io.read_rows("slope.csv")}


def refused(priced: bool, widened: float, top: float) -> bool:
    """Returns whether a stop is rejected at a stress level.

    A stop is rejected when the data prices no distance that meets the share, or when the widened minimum distance
    is above the maximum distance.
    """
    return not priced or widened > top


def stage_stress() -> None:
    """Writes `stress_widening_markets.csv` and `stress_widening.csv`, the widening of the minimum distance at stress levels.

    The widened minimum distance is the smallest distance whose premium is within its share of the distance. The
    distance is also at or above the market's minimum level distance. The premium used is the loaded curve, with its
    shortfall part multiplied by the stressed-to-normal ratio. The ratio comes from the hours in which the engine's
    stress levels act, and it is at least 1.
    """
    prem = {r["symbol"]: r for r in io.read_rows("premium.csv")}
    top = proposed_maxima()
    curves = {}
    for r in io.read_rows("premium_curves.csv"):
        curves.setdefault(r["symbol"], {})[r["distance_bps"]] = r["loaded_bps"]
    spread = inputs.spreads_bps(launch_markets())
    floors = {m["symbol"]: m["min_level_distance_bps"] / 1e4 for m in launch_markets()}
    rows = []
    for t in tracks.hourly_tracks():
        loaded = np.array([curves[t.symbol][round(d * 1e4, 4)] for d in sim.DISTANCES])
        sp = spread[t.symbol]
        normal, _ = point_curve(t, None, 0.0)
        for level, q in STRESS_QUANTILES.items():
            stressed, n = point_curve(t, stress_mask(q), 0.0)
            with np.errstate(invalid="ignore", divide="ignore"):
                ratio = np.where(np.isfinite(stressed) & np.isfinite(normal), stressed / normal, np.nan)
            filled = np.where(np.isfinite(ratio), ratio, np.nanmedian(ratio) if np.isfinite(ratio).any() else 1.0)  # An unpriced ratio takes the median ratio, or 1 when none is priced.
            at = premium.minimum_distance((loaded - sp) * np.maximum(filled, 1.0) + sp, prem[t.symbol]["share_used"], floors[t.symbol])
            base = prem[t.symbol]["min_distance_bps"]
            widened = float(sim.DISTANCES[at] * 1e4) if at is not None else float(sim.DISTANCES[-1] * 1e4)  # When no distance is priced, the widened distance is set to the grid's widest, which is a lower limit.
            rows.append({"symbol": t.symbol, "asset_class": t.asset_class, "level": level, "stress_entries": n,
                         "median_cost_ratio": float(np.nanmedian(filled)), "priced": at is not None,
                         "min_distance_bps": widened, "normal_min_distance_bps": base, "multiple": widened / base,
                         "max_distance_bps": top[t.symbol], "refused": refused(at is not None, widened, top[t.symbol])})
    io.write_rows("stress_widening_markets.csv", rows)
    out = []
    for cls in dict.fromkeys(r["asset_class"] for r in rows):
        for level in STRESS_QUANTILES:
            sel = [r for r in rows if r["asset_class"] == cls and r["level"] == level]
            m = [r["multiple"] for r in sel]
            out.append({"asset_class": cls, "level": level, "markets": len(m), "unpriced": sum(not r["priced"] for r in sel),
                        "refused": sum(r["refused"] for r in sel), "median_multiple": float(np.median(m)), "max_multiple": float(max(m)),
                        "proposed_multiple": float(np.ceil(np.median(m) * 2) / 2)})
    for r in out:  # A deeper stress level never widens the distance less than a shallower one.
        if r["level"] == 2:
            one = next(x for x in out if x["asset_class"] == r["asset_class"] and x["level"] == 1)
            r["proposed_multiple"] = max(r["proposed_multiple"], one["proposed_multiple"])
    for r in out:  # Counts what the proposed class multiple rejects, which is the markets whose widened minimum distance is above their maximum distance.
        sel = [x for x in rows if x["asset_class"] == r["asset_class"] and x["level"] == r["level"]]
        r["refused_at_proposed"] = sum(x["normal_min_distance_bps"] * r["proposed_multiple"] > x["max_distance_bps"] for x in sel)
    io.write_rows("stress_widening.csv", out)


# The house NAVs, in dollars, at which the caps are evaluated.
NAVS = (30_500_000, 61_000_000, 122_000_000, 244_000_000, 1_000_000_000)
# The shares of positions that carry a guaranteed stop, which the caps are evaluated at.
BOOK_SHARES = (0.10, caps.BOOK_SHARE, 0.50)


def mix_shares(markets: list[dict]) -> dict[str, float]:
    """Returns the cap study's market mix, which weights each market by its daily volume, for the launch markets.

    The shares are scaled to sum to one.
    """
    with MIX.open() as fh:
        raw = {r["symbol"]: float(r["share"]) for r in csv.DictReader(fh)}
    kept = {m["symbol"]: raw[m["symbol"]] for m in markets}
    total = sum(kept.values())
    return {k: v / total for k, v in kept.items()}


def house_cap(m: dict, nav: float) -> float:
    """Returns a market's house exposure cap at `nav`, which is its share of `nav` or its dollar floor, whichever is larger."""
    return max(m["house_cap_bps"] / 1e4 * nav, float(m["house_cap_floor"]))


def total_cap(g: dict, nav: float) -> float:
    """Returns the total house exposure cap at `nav`, which is its share of `nav` or its dollar floor, whichever is larger."""
    return max(g["params"]["house_total_cap_bps"] / 1e4 * nav, float(g["params"]["house_total_cap_floor"]))


def level_one(g: dict) -> float:
    """Returns the utilisation of the cap, as a fraction, at which stress level 1 starts."""
    return g["params"]["stress_levels"][1]["trigger"]["utilisation_bps"] / 1e4


def weekly_tables(markets, hourly, daily, d_min, kappa) -> dict:
    """Returns the weekly shortfalls, keyed by market, side, label and span.

    The label `gs` is a stop at the market's minimum distance. The label `ordinary` is an ordinary position's
    whole-gap loss in the same weeks, which is a stop at distance 0. The span `window` is the hourly window, and
    `long` is the long history.
    """
    dates, symbols, x = gaps.load_daily()
    window = {t.symbol: t for t in hourly}
    long_ = {t.symbol: t for t in daily}
    out = {}
    for m in markets:
        s = m["symbol"]
        for side in ("long", "short"):
            for label, dist in (("gs", d_min[s]), ("ordinary", 0.0)):
                out[(s, side, label, "window")] = caps.weekly_shortfall(window[s], dist, side, kappa[s])
                if s in long_:
                    out[(s, side, label, "long")] = caps.weekly_shortfall(long_[s], dist, side)
                else:
                    sp = gaps.spans(dates, x, symbols.index(s), FUTURES.get(s))
                    out[(s, side, label, "long")] = caps.weekly_from_spans(sp, dist, side)
    return out


def joint(weekly: dict, weights: dict[str, float], side: str, label: str, span: str) -> dict:
    """Returns, for each calendar week, the sum over markets of the weight times the market's weekly shortfall.

    The `side` is `long`, `short` or `adverse`. The side `adverse` takes each market's worse side.
    """
    weeks = set()
    for (s, sd, lb, sp), v in weekly.items():
        if lb == label and sp == span:
            weeks |= set(v)
    out = {}
    for w in weeks:
        total = 0.0
        for s, wt in weights.items():
            vals = [weekly[(s, sd, label, span)].get(w, 0.0) for sd in ("long", "short")]
            total += wt * (max(vals) if side == "adverse" else vals[0 if side == "long" else 1])
        out[w] = total
    return out


def stage_caps() -> None:
    """Writes the caps of each market and of the total, and the worst joint weeks.

    The files are `caps_market.csv`, `caps_joint_weeks.csv`, `caps_nav.csv` and `caps_total.json`.
    """
    g = genesis()
    markets = launch_markets()
    prem = {r["symbol"]: r for r in io.read_rows("premium.csv")}
    d_min = {s: r["min_distance_bps"] / 1e4 for s, r in prem.items() if r.get("min_distance_bps") not in (None, "")}
    kappa = {s: r["kappa"] for s, r in prem.items()}
    hourly = tracks.hourly_tracks()
    daily = inputs.share_tracks()
    longrun = {t.symbol: t for t in daily}
    mix = mix_shares(markets)
    u1 = level_one(g)
    w = caps.SHARE_OF_LEVEL_ONE
    weekly = weekly_tables(markets, hourly, daily, d_min, kappa)
    rows = []
    for t in hourly:
        s = t.symbol
        gap = caps.worst_gap(longrun.get(s, t), kappa[s] if s not in SHARES else 1.0)
        h = caps.minimum_gap_cost(gap, d_min[s])
        side = max(h, key=h.get)
        ordinary = gap["down"] if side == "long" else gap["up"]
        ratio = min(1.0, w * u1 * ordinary / h[side]) if h[side] > 0 else 1.0
        m = next(x for x in markets if x["symbol"] == s)
        rows.append({"symbol": s, "mix_share": mix[s], "house_cap_bps": m["house_cap_bps"], "house_cap_floor": float(m["house_cap_floor"]),
                     "worst_gap_down_bps": gap["down"] * 1e4, "worst_gap_up_bps": gap["up"] * 1e4, "min_distance_bps": d_min[s] * 1e4,
                     "worst_shortfall_bps": h[side] * 1e4, "worst_side": side, "cap_over_house_cap": ratio})
    io.write_rows("caps_market.csv", rows)
    ratio_m = {r["symbol"]: r["cap_over_house_cap"] for r in rows}
    # The total cap is the same calculation over the worst joint week of the launch market mix, in the long history.
    ord_week = joint(weekly, mix, "adverse", "ordinary", "long")
    gs_week = joint(weekly, mix, "adverse", "gs", "long")
    total_ratio = min(1.0, w * u1 * max(ord_week.values()) / max(gs_week.values()))
    worst = sorted(gs_week, key=gs_week.get, reverse=True)[:12]
    io.write_rows("caps_joint_weeks.csv", [{"week": f"{a}-W{b:02d}", "mix_shortfall_bps": gs_week[(a, b)] * 1e4, "mix_ordinary_loss_bps": ord_week.get((a, b), 0.0) * 1e4}
                                          for a, b in worst])
    nav_rows = []
    for nav in NAVS:
        total = total_cap(g, nav)
        n_m = {m["symbol"]: ratio_m[m["symbol"]] * house_cap(m, nav) for m in markets}
        scale = min(1.0, total_ratio * total / sum(n_m.values()))
        for share in BOOK_SHARES:
            book = {m["symbol"]: min(mix[m["symbol"]] * total, house_cap(m, nav)) * share for m in markets}
            held = {s: min(book[s], n_m[s] * scale) for s in book}
            for label, span in (("window", "window"), ("long history", "long")):
                for side in ("long", "short", "adverse"):
                    weeks = joint(weekly, held, side, "gs", span)
                    worst_loss = max(weeks.values())
                    nav_rows.append({"nav": nav, "book_share": share, "history": label, "side": side,
                                     "gs_notional": sum(held.values()), "unconstrained_notional": sum(book.values()),
                                     "worst_week_shortfall": worst_loss, "worst_week_share_of_nav": worst_loss / nav})
    io.write_rows("caps_nav.csv", nav_rows)
    io.write_json("caps_total.json", {"level_one_utilisation": u1, "share_of_level_one": w, "total_cap_over_house_cap": total_ratio,
                                      "worst_ordinary_week_bps": max(ord_week.values()) * 1e4, "worst_gs_week_bps": max(gs_week.values()) * 1e4})


CHECKED_SHARE = "MSFT"   # the share whose row the study checks against its largest gaps


def stage_events() -> None:
    """Writes `earnings_window.csv` for every share, and `largest_gaps.csv` and `gap_sensitivity.csv` for `CHECKED_SHARE`."""
    from gstops import events

    io.write_rows("earnings_window.csv", events.earnings_window(inputs.share_tracks()))
    hourly, daily = events.market_tracks(CHECKED_SHARE)
    largest = events.largest_gaps(hourly, daily)
    io.write_rows("largest_gaps.csv", [{"symbol": CHECKED_SHARE} | {k: v for k, v in e.items() if k != "step"} for e in largest])
    io.write_rows("gap_sensitivity.csv", events.gap_sensitivity(CHECKED_SHARE, hourly, largest))


def slope_rows(premium_rows: list[dict], curve_rows: list[dict]) -> list[dict]:
    """Returns the slope and the maximum distance of each market in `premium_rows`.

    They come from the market's loaded cost per trigger at each grid distance in `curve_rows`.
    """
    from gstops import slope

    grid = sim.DISTANCES * 1e4
    curves: dict = {}
    for r in curve_rows:
        curves.setdefault(r["symbol"], {})[round(r["distance_bps"], 6)] = r["loaded_bps"]
    rows = []
    for r in premium_rows:
        s = r["symbol"]
        cost = [curves[s].get(round(d, 6)) for d in grid]
        loaded = np.array([np.nan if c in (None, "") else float(c) for c in cost])
        at = int(np.argmin(np.abs(grid - r["min_distance_bps"])))
        base = slope.round_up_tenth(r["premium_bps"])
        f = slope.fit(grid, loaded, at, base)
        d_max = float(grid[f["top"]])
        rows.append({"symbol": s, "asset_class": r["asset_class"], "min_distance_bps": r["min_distance_bps"], "base_premium_bps": base,
                     "slope_milli": f["slope_milli"], "max_distance_bps": d_max, "premium_at_max_bps": f["premium_tenth"] / 10,
                     "premium_share_of_max": f["premium_tenth"] / 10 / d_max, "priced_distances_used": f["top"] - at,
                     "fixed_premium_max_distance_bps": r["max_distance_bps"]})
    return rows


def stage_slope() -> None:
    """Writes `slope.csv`, with the premium's slope and the maximum distance that it allows for each market."""
    io.write_rows("slope.csv", slope_rows(io.read_rows("premium.csv"), io.read_rows("premium_curves.csv")))


def stage_proposal() -> None:
    """Writes `proposal.toml`."""
    from gstops import proposal

    (proposal.RESULTS / "proposal.toml").write_text(proposal.proposal_toml())


def stage_report() -> None:
    """Writes `report.md`."""
    from gstops import report

    report.write()

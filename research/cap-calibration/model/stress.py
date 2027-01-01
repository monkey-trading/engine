"""Calibrates the stress triggers: the fast-move thresholds and window, the divergence shares and the utilisation levels.

The engine's automatic stress level rises at once when any reading meets a level's trigger. It steps down only after
`stress_cooldown_ms` (`stress.rs`). A trigger should fire when the house's risk actually rises, and not on noise. This
module chooses each trigger from the market statistics and from the Monte Carlo in `simulate.py`.

Fast move. The trigger reads the largest distance of the index mid from the lowest or highest mid of a trailing
window, in basis points (`record_move`). Each market's per-second volatility comes from the Parkinson range of its
hourly bars. The module simulates hour-long paths at one-second steps under that volatility. For each candidate
threshold, the paths give the share of time at each stress level, using the engine's bucketed window and its
cooldown hysteresis. They also give the volatility percentile of the hours in which level 1 fires.

- A threshold passes when the flow-weighted time at level 1 is at most `MOVE_L1_TIME`. The flow-weighted time at
  level 2 must be at most `MOVE_L2_TIME`. Every market's time at level 1 must be at most `MOVE_L1_MAX_TIME`.
- The module takes the most protective candidate that passes, which is the one with the lowest thresholds.
- The module reports the mean volatility percentile of the firing hours but does not use it to choose. The
  percentile rises with the threshold whatever the thresholds are.

Divergence. A reading of `d` basis points means that the venue mids are `d` apart.

- With two fresh sources, the index mid is their midpoint. A fill at the index mid then loses up to `d/2` if the
  mark snaps to the other venue, and `d/4` on average if the snap is uniform.
- With more fresh sources, the index is their median. The median can sit closer to one extreme, so `d/2`
  understates the worst case, and the chosen shares are conservative under it.
- A share `s` of a market's divergence bound `B` fires at `d = ceil(s*B/10000)`, because the engine truncates the
  share.
- The chosen share is the lowest whose worst-case stale-fill loss at fire covers the level's minimum spread on the
  market with the tightest bound (`d/2 >= min_spread`).
- The module also reports the expected-cost rule (`d/4 >= min_spread`), which the tightest-bound markets cannot
  meet.

Utilisation. This is the house's exposure in a market as a share of the market's cap, taken from the hourly books of
the Monte Carlo.

- A candidate level's fire rate is the share of open hours at or above that level, for each family of floors.
- The levels are chosen from the fire rates and from the house's mean exposure on the hours that fire.
- Level 2 is fixed just inside the cap, because widening is the last protection before refusals start.
- Level 1 is the lowest candidate whose flow-weighted fire rate is at most `UTIL_L1_TIME` on the launch-relevant floor
  families. Every market with at least 1% of the flow must also have a fire rate of at most `UTIL_L1_MAX_TIME`.
- The risk of one fire is the exposure at the fire times the market's p99 next-mark gap (`gap_tables`).
"""
import math
from dataclasses import replace

import numpy as np

from model import prices, simulate

BPS = 1e4
MOVE_BUCKETS = 10  # The same as `MOVE_BUCKETS` in `stress.rs`.

# The limits on a choice, so that a trigger does not fire on noise. The first two are the most flow-weighted trading
# time that a move trigger may spend at level 1 and at level 2. The third is the most time that any one market may
# spend at level 1.
MOVE_L1_TIME = 0.01
MOVE_L2_TIME = 0.001
MOVE_L1_MAX_TIME = 0.05
# The most flow-weighted fire rate of a utilisation level, for each launch-relevant family of floors.
UTIL_L1_TIME = 0.02
# The most fire rate of a utilisation level on any single market with at least 1% of the flow.
UTIL_L1_MAX_TIME = 0.05

# The minimum spreads, in basis points, of stress levels 1 and 2 that `level_spreads` uses when the genesis has no
# stress level for them.
DEFAULT_MIN_SPREAD_BPS = (2, 10)


def level_spreads(genesis: dict) -> tuple[int, int]:
    """Returns the minimum spreads of stress levels 1 and 2 in the genesis, in basis points.

    A level that the genesis does not list takes its value from `DEFAULT_MIN_SPREAD_BPS`.
    """
    levels = genesis.get("params", {}).get("stress_levels", [])
    spreads = [level["min_spread_bps"] for level in levels[1:3]]
    while len(spreads) < 2:
        spreads.append(DEFAULT_MIN_SPREAD_BPS[len(spreads)])
    return spreads[0], spreads[1]

MOVE_WINDOWS_MS = (30_000, 60_000, 120_000)
MOVE_CANDIDATES_BPS = ((50, 150), (60, 150), (75, 200), (100, 250), (150, 300))
UTIL_CANDIDATES_BPS = (5000, 6000, 7000, 7500, 8000, 8500, 9000, 9500, 9800)
# The floor family that the utilisation choice reports but does not calibrate to. Its caps are so small that every
# level fires constantly. That is a property of those floors and not of the level.
EXCLUDED_FAMILY = "uniform_1M"


def engine_move_measures(mids: np.ndarray, window_s: int) -> np.ndarray:
    """Returns the engine's move reading at a one-second cadence.

    For each second, the reading is the larger of the current mid's distances, in basis points, from the lowest
    mid and from the highest mid of the trailing window. The window uses the engine's bucket compaction
    (`record_move`). Each bucket covers `window_s/10` seconds and holds its low and high mid. A bucket is dropped
    once its newest mid is more than `window_s` seconds old.
    """
    width = max(window_s // MOVE_BUCKETS, 1)
    n = mids.shape[-1]
    flat = mids.reshape(-1, n)
    out = np.empty_like(flat)
    for row in range(flat.shape[0]):
        buckets = []
        for t in range(n):
            mid = flat[row, t]
            while buckets and t - buckets[0][1] > window_s:
                buckets.pop(0)
            if buckets and t - buckets[-1][0] < width:
                first, _, low, high = buckets[-1]
                buckets[-1] = (first, t, min(low, mid), max(high, mid))
            else:
                buckets.append((t, t, mid, mid))
            low = min(b[2] for b in buckets)
            high = max(b[3] for b in buckets)
            out[row, t] = max((mid - low) / low * BPS, (high - mid) / high * BPS)
    return out.reshape(mids.shape)


def stress_levels(measure: np.ndarray, t1: float, t2: float, cooldown_s: int) -> np.ndarray:
    """Returns the automatic stress level at each second, using the engine's hysteresis (`step_auto`).

    The level rises at once when the reading meets a threshold. It falls only `cooldown_s` seconds after the last
    change.
    """
    flat = measure.reshape(-1)
    out = np.empty(flat.shape, dtype=np.int8)
    auto, since = 0, -cooldown_s
    for i, m in enumerate(flat):
        target = 2 if m >= t2 else 1 if m >= t1 else 0
        if target > auto or (target < auto and i - since >= cooldown_s):
            auto, since = target, i
        out[i] = auto
    return out.reshape(measure.shape)


def _levels_from_targets(targets: np.ndarray, cooldown_s: int) -> np.ndarray:
    """Returns the level for a series of target levels, in time proportional to the number of events.

    The level changes only when the target changes, and when the cooldown lapses after a rise. The function fills
    each span between two events with the constant level that the span carries. The result matches `stress_levels`
    second by second.
    """
    n = len(targets)
    change = np.nonzero(np.diff(targets, prepend=targets[:1]))[0]
    out = np.empty(n, dtype=np.int8)
    auto, since, pos, ci = 0, -cooldown_s, 0, 0
    while pos < n:
        nxt = change[ci] if ci < len(change) else n
        tau = int(targets[pos])
        if tau > auto:
            auto, since = tau, pos
            out[pos:nxt] = auto
            pos, ci = nxt, ci + 1
        elif tau == auto:
            out[pos:nxt] = auto
            pos, ci = nxt, ci + 1
        else:
            lapse = since + cooldown_s
            if lapse >= nxt:
                out[pos:nxt] = auto
                pos, ci = nxt, ci + 1
            else:
                if lapse > pos:
                    out[pos:lapse] = auto
                auto, since = tau, max(lapse, pos)
                pos = max(lapse, pos)
    return out


def _crossing_events(measure: np.ndarray, t1: float, t2: float, cooldown_s: int) -> np.ndarray:
    """Returns `stress_levels` for each simulated path, computed with `_levels_from_targets`.

    Each row is an independent hour, so the cooldown must not carry over from one row to the next.
    """
    return np.stack(
        [
            _levels_from_targets(np.where(row >= t2, 2, np.where(row >= t1, 1, 0)).astype(np.int8), cooldown_s)
            for row in measure.reshape(-1, measure.shape[-1])
        ]
    ).reshape(measure.shape)


def move_tables(bars: np.ndarray, symbols: list[str], mix: np.ndarray, hours_per_market: int, seed: int, cooldown_s: int = 300) -> list[dict]:
    """Returns one row for each market, window and candidate pair of thresholds.

    A row holds the share of seconds at level 1 or higher and at level 2 or higher, with hysteresis. It also holds
    the mean volatility percentile of the hours in which level 1 fires, and quantiles of the move reading.

    The function samples `hours_per_market` open hours of each market, with replacement. It simulates each sampled
    hour as a Brownian path at one-second steps, with the hour's Parkinson volatility. The tables therefore show
    what the trigger reads in a typical hour of each volatility regime.
    """
    is_open = bars[..., 0] != prices.CLOSED
    parkinson = np.where(is_open, (bars[..., 1] - bars[..., 2]).astype(np.float64) / 1e6 / np.sqrt(4 * np.log(2)), 0.0)
    sigma_sec = parkinson / np.sqrt(3600)
    rng = np.random.default_rng(seed)
    rows = []
    warmup_s = 2 * max(w // 1000 for w in MOVE_WINDOWS_MS)
    for m, symbol in enumerate(symbols):
        hours = np.nonzero(is_open[:, m])[0]
        take = hours[rng.integers(0, len(hours), size=min(hours_per_market, len(hours)))]
        sigma = sigma_sec[take, m]
        # The engine's window persists across hours. Two window lengths of warm-up give every hour a full window
        # from its first recorded second. The readings from the warm-up are discarded.
        draws = rng.standard_normal((len(take), warmup_s + 3600)) * sigma[:, None]
        mids = np.exp(np.cumsum(draws, axis=1))
        sig_min = np.median(sigma) * np.sqrt(60) * BPS
        for window_s in (w // 1000 for w in MOVE_WINDOWS_MS):
            measure = engine_move_measures(mids, window_s)
            q = np.quantile(measure[:, warmup_s:], [0.5, 0.9, 0.99, 0.999])
            for t1, t2 in MOVE_CANDIDATES_BPS:
                # The hysteresis runs over the full path, including the warm-up. A level that a crossing during the
                # warm-up raised still holds into the recorded hour, as it does in the engine. Only the warm-up
                # segment's levels and readings are discarded.
                levels = _crossing_events(measure, t1, t2, cooldown_s=cooldown_s)[:, warmup_s:]
                fired = levels >= 1
                vol_pct = float(np.mean([np.mean(sigma[h] > sigma) for h in np.unique(np.nonzero(fired.reshape(len(take), -1))[0])])) if fired.any() else None
                rows.append(
                    {
                        "symbol": symbol,
                        "window_s": window_s,
                        "mix": float(mix[m]),
                        "sigma_min_bps": round(float(sig_min), 3),
                        "q50": round(float(q[0]), 3),
                        "q90": round(float(q[1]), 3),
                        "q99": round(float(q[2]), 3),
                        "q999": round(float(q[3]), 3),
                        "t1": t1,
                        "t2": t2,
                        "time_l1": round(float((levels >= 1).mean()), 6),
                        "time_l2": round(float((levels >= 2).mean()), 6),
                        "vol_pct_l1": None if vol_pct is None else round(vol_pct, 3),
                    }
                )
    return rows


def choose_move(rows: list[dict], window_s: int) -> dict:
    """Returns the most protective pair of thresholds (t1, t2) at `window_s` that meets every limit.

    The limits are:
    - the flow-weighted time at level 1 is at most `MOVE_L1_TIME`;
    - the flow-weighted time at level 2 is at most `MOVE_L2_TIME`;
    - every market's time at level 1 is at most `MOVE_L1_MAX_TIME`.

    The result also holds the mix-weighted mean volatility percentile of the hours in which level 1 fires. The
    function reports that percentile and does not use it to choose, because the percentile rises with the
    threshold. Raises `ValueError` when no candidate meets the limits.
    """
    pool = [r for r in rows if r["window_s"] == window_s]
    candidates = sorted({(r["t1"], r["t2"]) for r in pool})
    feasible = []
    for t1, t2 in candidates:
        cand = [r for r in pool if (r["t1"], r["t2"]) == (t1, t2)]
        total_mix = sum(r["mix"] for r in cand)
        l1 = sum(r["time_l1"] * r["mix"] for r in cand) / total_mix
        l2 = sum(r["time_l2"] * r["mix"] for r in cand) / total_mix
        worst = max(r["time_l1"] for r in cand)
        if l1 <= MOVE_L1_TIME and l2 <= MOVE_L2_TIME and worst <= MOVE_L1_MAX_TIME:
            pcts = [
                (r["vol_pct_l1"], r["mix"])
                for r in pool
                if (r["t1"], r["t2"]) == (t1, t2) and r["vol_pct_l1"] not in (None, "") and r["mix"] > 0
            ]
            mean_pct = sum(p * w for p, w in pcts) / sum(w for _, w in pcts) if pcts else None
            feasible.append((t1, t2, mean_pct))
    if not feasible:
        raise ValueError(f"no move candidate at window {window_s}s passes the bounds")
    t1, t2, mean_pct = min(feasible, key=lambda c: (c[0], c[1]))
    return {"window_s": window_s, "move_bps_l1": t1, "move_bps_l2": t2, "mean_vol_pct_l1": mean_pct}


def divergence_tables(genesis: dict, launch_shares: tuple = (6000, 8000), calibrated: dict | None = None) -> list[dict]:
    """Returns one row for each market and each of two share sets, `launch` and `calibrated`.

    A row holds each level's share of the market's divergence bound and the divergence in basis points at which
    the level fires. It also holds the expected loss of a stale fill at the fire, which assumes a uniform snap,
    and the worst-case loss. The two share sets are `launch_shares` and the shares in `calibrated`. A share of
    None is a trigger that the level omits.
    """
    calibrated = calibrated or choose_divergence(genesis)
    spread1, spread2 = level_spreads(genesis)
    rows = []
    for market in genesis["markets"]:
        bound = market["price_rules"]["max_divergence_bps"]
        shares = ((launch_shares[0], launch_shares[1]), (calibrated["divergence_share_l1"], calibrated["divergence_share_l2"]))
        for label, (s1, s2) in (("launch", shares[0]), ("calibrated", shares[1])):
            # The engine truncates the share (`divergence_share_bps` in `stress.rs`), so a share s first fires
            # at ceil(s*B/10000) basis points of divergence. A None share is an omitted trigger, and the level
            # then fires on no divergence reading.
            d1 = math.ceil(s1 * bound / 10000) if s1 is not None else None
            d2 = math.ceil(s2 * bound / 10000) if s2 is not None else None
            rows.append(
                {
                    "symbol": market["symbol"],
                    "bound_bps": bound,
                    "share": label,
                    "divergence_share_l1": s1,
                    "divergence_share_l2": s2,
                    "divergence_bps_l1": None if d1 is None else round(d1, 2),
                    "divergence_bps_l2": None if d2 is None else round(d2, 2),
                    "expected_cost_l1": None if d1 is None else round(d1 / 4, 2),
                    "worst_cost_l1": None if d1 is None else round(d1 / 2, 2),
                    "spread_l1": spread1,
                    "expected_cost_l2": None if d2 is None else round(d2 / 4, 2),
                    "worst_cost_l2": None if d2 is None else round(d2 / 2, 2),
                    "spread_l2": spread2,
                }
            )
    return rows


def choose_divergence(genesis: dict) -> dict:
    """Returns the chosen divergence shares of levels 1 and 2, with the tightest bound and how each was chosen.

    The chosen share is the lowest one whose worst-case stale-fill loss at the fire covers the level's minimum
    spread on the market with the tightest divergence bound. The engine truncates the share
    (`divergence_share_bps`). A share `s` on a bound `B` therefore first fires at `ceil(s*B/10000)` basis points,
    and the loss at that reading is `ceil(s*B/10000)/2`. The lowest share with `ceil(s*B/10000) >= 2*spread` is
    `floor((2*spread-1)*10000/B) + 1`.

    A level whose minimum spread is zero omits the divergence trigger, and its share is None. A level whose
    share would exceed 10,000 is infeasible. Level 1 then has no share. Level 2 falls back to 9500, which fires
    one basis point inside the widest bound when that bound is 25.

    The expected-cost rule (`d/4 >= min_spread`) is reported in `divergence_tables`. The tightest-bound markets
    cannot meet it.
    """
    bounds = [m["price_rules"]["max_divergence_bps"] for m in genesis["markets"] if m["price_rules"]["max_divergence_bps"] > 0]
    tightest = min(bounds)
    spread1, spread2 = level_spreads(genesis)

    def lowest_share(spread_bps: int) -> tuple[str, int | None]:
        # A zero minimum spread makes the cost criterion vacuous, because widening costs nothing. The level then
        # needs no divergence trigger. In the engine, a share of 0 means that the level fires on every reading,
        # because `is_met` compares the reading with `>= 0`. "No trigger" is therefore an omitted
        # `divergence_share_bps`, which this function encodes as ("omit", None).
        if spread_bps <= 0:
            return ("omit", None)
        share = (2 * spread_bps - 1) * 10_000 // tightest + 1
        return ("share", share) if share <= 10_000 else ("infeasible", None)

    kind1, share1 = lowest_share(spread1)
    kind2, share2 = lowest_share(spread2)
    return {
        # A share of None means that the level has no divergence trigger. The value 9500 is the level-2 fallback
        # when its cost criterion is infeasible on the tightest markets.
        "divergence_share_l1": share1,
        "divergence_share_l2": 9500 if kind2 == "infeasible" else share2,
        "tightest_bound_bps": tightest,
        "level1": kind1,
        "level2": "fallback" if kind2 == "infeasible" else kind2,
    }


def gap_tables(bars: np.ndarray, symbols: list[str]) -> dict[str, dict]:
    """Returns, for each market, the p99 and p999 of the absolute log move between consecutive open hours' closes.

    The values are in basis points and come from the hourly history. Each is the gap that a market's open book
    can take in one mark-to-market step.
    """
    is_open = bars[..., 0] != prices.CLOSED
    # The log level of the close. Each open bar adds its gap and its close move, and a closed bar leaves the level
    # unchanged. A closure's jump therefore lands on the reopening bar, as in `prices.build`.
    log_close = np.cumsum(np.where(is_open, (bars[..., 0] + bars[..., 3]).astype(np.float64) / 1e6, 0.0), axis=0)
    out = {}
    for m, symbol in enumerate(symbols):
        hours = np.nonzero(is_open[:, m])[0]
        # The book's mark moves from one open hour's close to the next open hour's close, whenever that hour
        # comes. A closure freezes the mark in between.
        gaps = [abs(log_close[b, m] - log_close[a, m]) for a, b in zip(hours[:-1], hours[1:])]
        q99, q999 = np.quantile(gaps, [0.99, 0.999])
        out[symbol] = {"gap_p99_bps": round(float(q99) * BPS, 2), "gap_p999_bps": round(float(q999) * BPS, 2)}
    return out


def utilisation(scenario, markets, bars, flow, floors_by_family: dict[str, np.ndarray], gaps: dict[str, dict], workers: int) -> list[dict]:
    """Returns the utilisation rows of a Monte Carlo run with the utilisation statistics on, one lane for each floor family.

    For each family, market and candidate level, the row holds the share of open hours at or above the level and the
    house's mean absolute exposure on those hours. The run has no limit on the total cap.
    """
    from model.experiments import NO_TOTAL_LIMIT

    families = list(floors_by_family)
    lanes = np.array([floors_by_family[f] for f in families])
    task = (
        replace(scenario, name="utilisation", utilisation_stats=True),
        markets,
        bars,
        flow,
        lanes,
        np.full(len(families), NO_TOTAL_LIMIT),
    )
    (out,) = simulate.run_many([task], workers)
    return utilisation_rows(out, markets.symbols, families, gaps)


def utilisation_rows(out: dict, symbols: list[str], families: list[str], gaps: dict[str, dict]) -> list[dict]:
    """Returns the utilisation table from the instrumented runs, summed over the batches.

    `simulate.run_many` concatenates the batches along the leading axis, and this function sums that axis. The
    fire rate of a row is over all of the market's open hours. The mean exposure and the p99 hole of a row cover
    only the hours at or above the row's level. The hole is the mean exposure times the market's p99 gap.
    """
    hist = out["util_hist"].sum(axis=0)  # Open-hour counts, shaped (102, markets, lanes).
    expo = out["util_expo"].sum(axis=0)  # USD of absolute exposure, shaped (102, markets, lanes).
    rows = []
    for lane, family in enumerate(families):
        for m, symbol in enumerate(symbols):
            n_open = hist[:, m, lane].sum()
            if n_open <= 0:
                continue
            at_or_above_count = np.cumsum(hist[::-1, m, lane])[::-1]
            at_or_above_expo = np.cumsum(expo[::-1, m, lane])[::-1]
            gap_p99 = gaps[symbol]["gap_p99_bps"]
            for level in UTIL_CANDIDATES_BPS:
                bucket = min(level // 100, 100)
                n_ge = at_or_above_count[bucket]
                expo_ge = at_or_above_expo[bucket]
                mean_expo = expo_ge / n_ge if n_ge > 0 else 0.0
                rows.append(
                    {
                        "family": family,
                        "symbol": symbol,
                        "level_bps": level,
                        "open_hours": int(n_open),
                        "fire_rate": round(float(n_ge / n_open), 6),
                        "mean_exposure_usd": round(float(mean_expo), 0),
                        "gap_p99_bps": gap_p99,
                        "p99_hole_usd": round(float(mean_expo * gap_p99 / BPS), 0),
                    }
                )
    return rows


def choose_utilisation(rows: list[dict], flow_by_symbol: dict[str, float]) -> dict:
    """Returns the chosen utilisation levels, with the fire rates that support them.

    Level 2 is 9500, just inside the cap. Widening is the last protection before refusals start.

    Level 1 is the lowest candidate whose flow-weighted fire rate is at most `UTIL_L1_TIME`. Every market with at
    least 1% of the flow must also have a fire rate of at most `UTIL_L1_MAX_TIME`. Both limits apply on the
    launch-relevant floor families, which are all the families except `EXCLUDED_FAMILY`. In the present study those
    are the house-cash 1% choice and the uniform $10M family. The `EXCLUDED_FAMILY` caps keep utilisation high
    whatever the level, so the table reports that family and the calibration ignores it.

    When no candidate passes, level 1 is None. The fire rates returned are then those of the highest candidate
    below level 2, and `highest_level_checked_bps` names that candidate.
    """
    flow = {s: w for s, w in flow_by_symbol.items() if w > 0}
    total = sum(flow.values())
    families = sorted({r["family"] for r in rows} - {EXCLUDED_FAMILY})
    eligible = [s for s, w in flow.items() if w / total >= 0.01]
    for level in sorted({r["level_bps"] for r in rows if r["level_bps"] < 9500}):
        fire = {f: 0.0 for f in families}
        worst = 0.0
        for r in rows:
            if r["level_bps"] != level or r["family"] == EXCLUDED_FAMILY or r["symbol"] not in flow:
                continue
            fire[r["family"]] += r["fire_rate"] * flow[r["symbol"]]
            if r["symbol"] in eligible:
                worst = max(worst, r["fire_rate"])
        fire = {f: w / total for f, w in fire.items()}
        if max(fire.values(), default=1.0) <= UTIL_L1_TIME and worst <= UTIL_L1_MAX_TIME:
            return {
                "utilisation_bps_l1": level,
                "utilisation_bps_l2": 9500,
                "fire_rate_by_family": {f: round(v, 5) for f, v in fire.items()},
                "worst_market_fire_rate": round(worst, 5),
            }
    # A level is a share of a cap. No candidate passes when a family's flow keeps a market near its cap, as for
    # BTC-USD and ETH-USD at 100x leverage. The table of fire rates then informs the choice of level 1.
    return {
        "utilisation_bps_l1": None,
        "utilisation_bps_l2": 9500,
        "fire_rate_by_family": {f: round(v, 5) for f, v in fire.items()},
        "worst_market_fire_rate": round(worst, 5),
        "highest_level_checked_bps": level,
    }

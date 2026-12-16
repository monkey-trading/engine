"""Each class's price tolerance, from how far honest quotes sit from what an observer and a voter can check.

`derive/quotes.py` gives each vantage point's distance from the node's logged quotes at the same stamps, and
`derive/references.py` each logged quote's distance outside its source's published trade range for each window.
Both are honest distances: the node logged what the venues sent. A rule's tolerance must exceed the largest honest
distance it sees, or an honest quote fails a vote; the room a skewed quote gets is that tolerance plus the half of
the range it can sit beyond. Hours are split into the cap study's strata by their Parkinson volatility against the
rogue-operator study's year of BTC-USD, ETH-USD and SOL-USD candles (`research/rogue-operator/data/derived/sample.json`):
the calm half and the top 1%.
"""

import json
import math
from collections import defaultdict
from pathlib import Path

import numpy as np

SAMPLE = Path(__file__).resolve().parents[2] / "rogue-operator" / "data" / "derived" / "sample.json"
QUANTILES = (0.5, 0.99, 0.999, 0.9999)
SYMBOLS = {"BTC": "BTC-USD", "ETH": "ETH-USD", "SOL": "SOL-USD"}


def quantile(hist: np.ndarray, bins: np.ndarray, q: float) -> float:
    n = hist.sum()
    if n == 0:
        return math.nan
    i = int(np.searchsorted(np.cumsum(hist), q * n, side="left"))
    return round(float(bins[i + 1]), 2)


def largest(hist: np.ndarray, bins: np.ndarray) -> float:
    nonzero = np.nonzero(hist)[0]
    return round(float(bins[nonzero[-1] + 1]), 2) if len(nonzero) else math.nan


def strata(path: Path = SAMPLE) -> dict[str, list[tuple[float, float]]]:
    sample = json.loads(path.read_text())
    return {m: [(s["vol_from"], s["vol_to"]) for s in v["strata"]] for m, v in sample["markets"].items()}


def stratum_of(vol: float, edges: list[tuple[float, float]]) -> int | None:
    """The stratum whose volatility range holds `vol`; the year's strata are contiguous and ascending."""
    if not math.isfinite(vol):
        return None
    for i, (_, hi) in enumerate(edges):
        if vol <= hi:
            return i
    return len(edges) - 1


def hour_strata(refs) -> dict[tuple[str, str], int]:
    edges = strata()
    out = {}
    for key, vol in zip(refs["vol_keys"], refs["vol"]):
        symbol, hour = str(key).split("|")
        s = stratum_of(float(vol), edges[SYMBOLS[symbol]])
        if s is not None:
            out[(symbol, hour)] = s
    return out


def group(keys, arrays, stratum_by_hour, symbol_at: int):
    """Sums each array's rows over hours, by the key without its hour and by the hour's stratum: `all`, `calm`
    (the quietest half of the year's hours) and `top 1%`."""
    out = defaultdict(lambda: [np.zeros(a.shape[1], dtype=np.int64) for a in arrays])
    for i, key in enumerate(keys):
        parts = str(key).split("|")
        head, hour, symbol = tuple(parts[:-1]), parts[-1], parts[symbol_at]
        s = stratum_by_hour.get((symbol, hour))
        for band in ("all", "calm" if s == 0 else None, "top 1%" if s == 4 else None):
            if band is None:
                continue
            for j, a in enumerate(arrays):
                out[head + (band,)][j] += a[i]
    return out


def summarise(quotes_path: Path, references_path: Path) -> dict:
    q = np.load(quotes_path)
    r = np.load(references_path)
    bins = q["bins"]
    by_hour = hour_strata(r)
    observers = []
    for key, (hist, counts) in sorted(group(q["keys"], [q["hist"], q["counts"]], by_hour, 1).items()):
        vantage, symbol, source, band = key
        row = {"vantage": vantage, "symbol": symbol, "source": source, "hours": band,
               "quotes": int(counts[0]), "exact": int(counts[1]), "no_view": int(counts[2]),
               "largest": largest(hist, bins)}
        row.update({f"p{q_ * 100:g}": quantile(hist, bins, q_) for q_ in QUANTILES})
        observers.append(row)
    rules = []
    for key, (hist, room, counts) in sorted(group(r["keys"], [r["hist"], r["room"], r["counts"]], by_hour, 0).items()):
        symbol, source, rule, band = key
        row = {"symbol": symbol, "source": source, "rule": rule, "hours": band, "quotes": int(counts[0]),
               "empty": int(counts[1]), "empty_share": counts[1] / counts[0] if counts[0] else math.nan,
               "largest_outside": largest(hist, bins), "p99.99_outside": quantile(hist, bins, 0.9999),
               "median_room": quantile(room, bins, 0.5), "p99_room": quantile(room, bins, 0.99)}
        rules.append(row)
    proposal = propose(rules)
    rule = proposal.get("crypto_rule", "trades±10s")
    return {"observers": observers, "rules": rules, "proposal": proposal,
            "aggregate": {flow: aggregate(r, rule=rule, scale=scale, strata_by_hour=by_hour)
                          for flow, scale in (("launch", 1.0), ("10x", 10.0))},
            "fill_test_rule": rule,
            "hours": {f"{s}|{h}": v for (s, h), v in sorted(by_hour.items())},
            "trade_gaps": trade_gaps(r)}


def trade_gaps(refs) -> list[dict]:
    """The longest each venue went without a published trade of each market, over every fetched hour, in seconds."""
    if "gap_keys" not in refs.files:
        return []
    longest = {}
    for key, gap in zip(refs["gap_keys"], refs["gaps"]):
        market, venue, hour = str(key).split("|")
        hours, top = longest.get((market, venue), (0, 0))
        longest[(market, venue)] = (hours + 1, max(top, int(gap)))
    return [{"market": m, "venue": v, "hours": h, "longest_s": round(g / 1000, 1)}
            for (m, v), (h, g) in sorted(longest.items())]


def supported(rule: str) -> bool:
    """Whether the whole pipeline can run on a reference rule: the hourly fill test (`derive/references.py`,
    `fill_test`) takes its statistics from a window of published trades, so a candle rule has none."""
    return rule.startswith("trades±")


def propose(rules: list[dict], max_empty: float = 0.01) -> dict:
    """Crypto's tolerance: of the supported trade-range rules (`supported`) judged over every market and source the
    recording holds, whose windows are empty for at most `max_empty` of quotes in each, the one leaving a skew the
    least room (its tolerance plus the median room), its tolerance the largest honest distance outside the range,
    rounded up to a whole bp."""
    everything = {(r["symbol"], r["source"]) for r in rules if r["hours"] == "all" and r["quotes"]}
    best = None
    for rule in sorted({r["rule"] for r in rules if supported(r["rule"])}):
        rows = [r for r in rules if r["rule"] == rule and r["hours"] == "all" and r["quotes"]]
        if {(r["symbol"], r["source"]) for r in rows} != everything or any(r["empty_share"] > max_empty for r in rows):
            continue
        tolerance = math.ceil(max(r["largest_outside"] for r in rows))
        room = round(tolerance + max(r["median_room"] for r in rows), 2)
        if best is None or room < best[2]:
            best = (rule, tolerance, room)
    if best is None:
        return {}
    return {"crypto": float(best[1]), "crypto_rule": best[0], "crypto_room_bps": best[2]}


def market_flows(scale: float = 1.0) -> dict:
    """Each crypto market's client flow at `scale` times launch flow, from the rogue-operator study's fill sizes on
    the cap study's flow (`research/rogue-operator/model/flow.py`), by base symbol."""
    import importlib.util

    path = Path(__file__).resolve().parents[2] / "rogue-operator" / "model" / "flow.py"
    spec = importlib.util.spec_from_file_location("rogue_flow", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return {m.split("-")[0]: f for m, f in module.market_flows(scale).items()}


def fills_per_hour(scale: float = 1.0) -> dict[str, float]:
    """Each crypto market's client fills an hour at `scale` times launch flow."""
    return {s: f.fills_per_second * 3600 for s, f in market_flows(scale).items()}


def effective_fills(fills: float, mean_size: float, second_moment: float, window_h: float = 1.0) -> float:
    """How many equally weighted, independent fills a window's notional-weighted mean is worth. Fills within one
    `INDEPENDENT_FILL_S` slot share an index error, so each slot weighs the notional its fills carry: with `fills`
    spread at random over K slots, sizes of mean m and second moment m2, K / (1 + K m2 / (fills m^2))."""
    slots = window_h * 3600 / INDEPENDENT_FILL_S
    return slots / (1 + slots * second_moment / (fills * mean_size * mean_size))


# One honest failure a year across the three crypto markets' hours, one-sided.
FALSE_FAILURES_PER_YEAR = 1.0
# Fills closer together than this share one index error, so an hour holds at most 3600 / this independent fills.
INDEPENDENT_FILL_S = 10


def z_for(false_failures_per_year: float, markets: int = 3, window_h: float = 1.0) -> float:
    """The one-sided normal quantile for `false_failures_per_year` across `markets` markets' windows of `window_h`."""
    p = false_failures_per_year / (markets * 8760 / window_h)
    lo, hi = 0.0, 10.0
    for _ in range(100):
        mid = (lo + hi) / 2
        if 0.5 * math.erfc(mid / math.sqrt(2)) > p:
            lo = mid
        else:
            hi = mid
    return hi


def bound_for(a: dict, window_h: float = 1.0) -> dict:
    """The test's bound over windows of `window_h` hours for one market's honest statistics (`aggregate`): the honest
    hours' mean plus `z` standard deviations of a window's statistic, from the spread of the honest hourly means, kept
    whole for longer windows since it may not average out, and the sampling noise of the window's fills."""
    independent = effective_fills(a["fills_per_hour"] * window_h, a["mean_fill"], a["fill_second_moment"], window_h)
    z = z_for(FALSE_FAILURES_PER_YEAR, window_h=window_h)
    headroom = z * math.sqrt(a["hourly_spread_bps"] ** 2 + a["sd_size_bps"] ** 2 / independent)
    return {"window_h": window_h, "independent_fills": independent, "z": z, "headroom_bps": headroom,
            "catches_bps": a["hourly_mean_size_bps"] + headroom}


def aggregate(refs, rule: str = "trades±10s", scale: float = 1.0, strata_by_hour: dict | None = None) -> dict:
    """The hourly fill test's bound by market, from the honest log (`derive/references.py`, `fill_test`): over an
    hour's fills, weighted by notional, the mean size of the index's distance from the mean trade. A skew in either
    direction raises it, so no fill, the signer's own included, offsets another. The bound is `bound_for` an hour:
    the honest hours' mean plus `z_for(FALSE_FAILURES_PER_YEAR)` standard deviations of an hour's statistic, the
    spread of the honest hourly means and the sampling noise of an hour's fills, as many as `effective_fills` gives
    for the flow's sizes. With fewer than two hours the spread is unknown and the bound is not set. Each stratum's
    hourly means are kept apart too, since the bound pools only the strata the hours fall in."""
    pooled = defaultdict(lambda: np.zeros(6))
    hourly = defaultdict(list)
    by_stratum = defaultdict(lambda: defaultdict(list))
    for key, f in zip(refs["fill_keys"], refs["fills"]):
        symbol, r, hour = str(key).split("|")
        if r != rule or f[0] == 0:
            continue
        pooled[symbol] += f
        hourly[symbol].append(f[5] / f[0])
        if strata_by_hour and (symbol, hour) in strata_by_hour:
            by_stratum[symbol][strata_by_hour[(symbol, hour)]].append(f[5] / f[0])
    flows = market_flows(scale)
    out = {}
    for symbol, (n, s, ss, _, _, size) in sorted(pooled.items()):
        mean, mean_size = s / n, size / n
        flow = flows[symbol]
        means = np.array(hourly[symbol])
        a = {"stamps": int(n), "hours": len(means), "mean_bps": mean,
             "sd_bps": math.sqrt(max(ss / n - mean * mean, 0.0)),
             "hourly_mean_size_bps": float(means.mean()),
             "sd_size_bps": math.sqrt(max(ss / n - mean_size * mean_size, 0.0)),
             "hourly_spread_bps": float(means.std(ddof=1)) if len(means) > 1 else math.nan,
             "largest_hourly_size_bps": float(means.max()),
             "hourly_mean_size_by_stratum": {str(k): float(np.mean(v)) for k, v in sorted(by_stratum[symbol].items())},
             "fills_per_hour": flow.fills_per_second * 3600, "mean_fill": flow.mean_fill,
             "fill_second_moment": float((flow.fill_sizes ** 2 * flow.fill_weights).sum())}
        out[symbol] = {**a, **bound_for(a)}
    return out

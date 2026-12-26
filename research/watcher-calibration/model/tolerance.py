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


def stratum_shares(path: Path = SAMPLE) -> dict[str, list[float]]:
    """Each stratum's share of the year's hours, by market: the calm half, the next 30%, 15%, 4% and the top 1%."""
    sample = json.loads(path.read_text())
    return {m: [s["rank_to"] - s["rank_from"] for s in v["strata"]] for m, v in sample["markets"].items()}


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
    rooms = {tuple(str(k).split("|")): h for k, h in zip(r["room_keys"], r["room"])}
    for key, (hist, counts) in sorted(group(r["keys"], [r["hist"], r["counts"]], by_hour, 0).items()):
        symbol, source, rule, band = key
        room = rooms[key]
        row = {"symbol": symbol, "source": source, "rule": rule, "hours": band, "quotes": int(counts[0]),
               "empty": int(counts[1]), "empty_share": counts[1] / counts[0] if counts[0] else math.nan,
               "largest_outside": largest(hist, bins), "p99.99_outside": quantile(hist, bins, 0.9999),
               "median_room": quantile(room, bins, 0.5), "p99_room": quantile(room, bins, 0.99)}
        rules.append(row)
    proposal = propose(rules)
    fill_rule, fill_empty = propose_fill_window(r)
    if fill_rule is None:
        fill_rule = proposal.get("crypto_rule", "trades±10s")
    return {"observers": observers, "rules": rules, "proposal": proposal,
            "aggregate": {flow: aggregate(r, rule=fill_rule, scale=scale, strata_by_hour=by_hour)
                          for flow, scale in (("launch", 1.0), ("10x", 10.0))},
            "fill_test_rule": fill_rule, "fill_test_empty": fill_empty,
            "hours": {f"{s}|{h}": v for (s, h), v in sorted(by_hour.items())},
            "trade_gaps": trade_gaps(r),
            "halts": sorted("|".join(h) for h in halt_hours(r)),
            "largest_outside_halts": outside_halts(r, bins)}


# A gap between a venue's published trades this long is a halt, not a quiet market.
HALT_MS = 300_000


def halt_hours(refs) -> set[tuple[str, str, str]]:
    """The (market, venue, hour)s a gap of `HALT_MS` or more between the venue's published trades of the market
    overlaps (`derive/references.py`, `gaps`)."""
    if "gap_keys" not in refs.files:
        return set()
    return {tuple(str(key).split("|")) for key, gap in zip(refs["gap_keys"], refs["gaps"]) if gap >= HALT_MS}


def trade_gaps(refs) -> list[dict]:
    """The longest each venue went without a published trade of each market, over every fetched hour and over the
    hours no halt overlaps (`halt_hours`), in seconds."""
    if "gap_keys" not in refs.files:
        return []
    longest = {}
    for key, gap in zip(refs["gap_keys"], refs["gaps"]):
        market, venue, hour = str(key).split("|")
        hours, top, calm = longest.get((market, venue), (0, 0, 0))
        longest[(market, venue)] = (hours + 1, max(top, int(gap)), calm if gap >= HALT_MS else max(calm, int(gap)))
    return [{"market": m, "venue": v, "hours": h, "longest_s": round(g / 1000, 1),
             "longest_outside_halts_s": round(c / 1000, 1)} for (m, v), (h, g, c) in sorted(longest.items())]


def outside_halts(refs, bins: np.ndarray) -> dict[str, dict[str, float]]:
    """Each trade rule's largest honest distance outside the range, by market and source, over the hours in which no
    halt of the source's venue (`halt_hours`) falls."""
    halts = halt_hours(refs)
    hists = {}
    for key, hist in zip(refs["keys"], refs["hist"]):
        symbol, source, rule, hour = str(key).split("|")
        if not supported(rule) or (SYMBOLS[symbol], source, hour) in halts:
            continue
        k = (rule, f"{symbol}|{source}")
        hists[k] = hists[k] + hist if k in hists else hist.copy()
    out = defaultdict(dict)
    for (rule, market), hist in sorted(hists.items()):
        out[rule][market] = largest(hist, bins)
    return dict(out)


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


def window_ms(rule: str) -> int:
    """A trade window rule's half-width in ms: `trades±5s` is 5,000."""
    return int(rule.removeprefix("trades±").removesuffix("s")) * 1000


def propose_fill_window(refs, max_empty: float = 0.01) -> tuple[str | None, dict]:
    """The hourly fill test's reference window, apart from the per-quote rule's: the shortest window of both venues'
    trades that holds a trade for all but `max_empty` of each market's stamps, counted against the widest window's.
    A stamp whose window holds no trade is left out of its hour's statistic, so the test cannot see a skew there; a
    shorter window follows the index more closely, so honest hours vary less and the bound is tighter.

    Returns the rule, or None when no window qualifies, and each window's empty share by market."""
    stamps = defaultdict(float)
    for key, f in zip(refs["fill_keys"], refs["fills"]):
        symbol, rule, _ = str(key).split("|")
        stamps[(symbol, rule)] += f[0]
    rules = sorted({rule for _, rule in stamps}, key=window_ms)
    symbols = sorted({symbol for symbol, _ in stamps})
    widest = rules[-1] if rules else None
    empty = {rule: {symbol: 1 - stamps[(symbol, rule)] / stamps[(symbol, widest)] if stamps[(symbol, widest)] else
                    math.nan for symbol in symbols} for rule in rules}
    chosen = next((rule for rule in rules if all(share <= max_empty for share in empty[rule].values())), None)
    return chosen, empty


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
    whole for longer windows since it may not average out, and the sampling noise of the window's fills. Also how many
    times as often honest windows fail the bound if the true spread of hourly means is `WIDER_SPREAD` times the
    measured one (`failures_if_spread_wider`)."""
    independent = effective_fills(a["fills_per_hour"] * window_h, a["mean_fill"], a["fill_second_moment"], window_h)
    z = z_for(FALSE_FAILURES_PER_YEAR, window_h=window_h)
    sampling = a["sd_size_bps"] ** 2 / independent
    headroom = z * math.sqrt(a["hourly_spread_bps"] ** 2 + sampling)
    wider = headroom / math.sqrt((WIDER_SPREAD * a["hourly_spread_bps"]) ** 2 + sampling)
    return {"window_h": window_h, "independent_fills": independent, "z": z, "headroom_bps": headroom,
            "catches_bps": a["hourly_mean_size_bps"] + headroom,
            "failures_if_spread_wider": math.erfc(wider / math.sqrt(2)) / math.erfc(z / math.sqrt(2))}


# A spread of hourly means this many times the measured one, against which each bound's failure rate is reported.
WIDER_SPREAD = 1.25


# The hours a volatility stratum needs before it takes a bound of its own; with fewer, the spread of its hourly means
# is too rough to set one, and its hours wait.
MIN_STRATUM_HOURS = 10


def honest_statistics(hours: list[np.ndarray], flow) -> dict:
    """The fill test's honest statistics over some hours' rows (`derive/references.py`, `fill_stats`): the distance's
    mean and sd over every stamp, the hourly means of its size, their mean and spread, and the flow's fills."""
    n, s, ss, _, _, size = np.sum(hours, axis=0)
    mean, mean_size = s / n, size / n
    means = np.array([f[5] / f[0] for f in hours])
    return {"stamps": int(n), "hours": len(means), "mean_bps": mean,
            "sd_bps": math.sqrt(max(ss / n - mean * mean, 0.0)),
            "hourly_mean_size_bps": float(means.mean()),
            "sd_size_bps": math.sqrt(max(ss / n - mean_size * mean_size, 0.0)),
            "hourly_spread_bps": float(means.std(ddof=1)) if len(means) > 1 else math.nan,
            "largest_hourly_size_bps": float(means.max()),
            "fills_per_hour": flow.fills_per_second * 3600, "mean_fill": flow.mean_fill,
            "fill_second_moment": float((flow.fill_sizes ** 2 * flow.fill_weights).sum())}


def aggregate(refs, rule: str = "trades±10s", scale: float = 1.0, strata_by_hour: dict | None = None) -> dict:
    """The hourly fill test's bound by market, from the honest log (`derive/references.py`, `fill_test`): over an
    hour's fills, weighted by notional, the mean size of the index's distance from the mean trade. A skew in either
    direction raises it, so no fill, the signer's own included, offsets another. The bound is `bound_for` an hour:
    the honest hours' mean plus `z_for(FALSE_FAILURES_PER_YEAR)` standard deviations of an hour's statistic, the
    spread of the honest hourly means and the sampling noise of an hour's fills, as many as `effective_fills` gives
    for the flow's sizes. With fewer than two hours the spread is unknown and the bound is not set.

    The distance widens as the price moves faster, so the bound is set per volatility stratum too (`strata`): each
    stratum holding `MIN_STRATUM_HOURS` hours or more takes a bound from its own hours, which applies to an hour whose
    published trades put it in that stratum. A stratum with fewer takes the bound of the nearest more volatile stratum
    that has one, which holds a calmer hour no tighter than its own would; a stratum more volatile than every one with
    a bound has none, and its hours are untested (`applied`, by stratum). The pooled bound covers only the strata the
    hours fall in."""
    hourly = defaultdict(list)
    by_stratum = defaultdict(lambda: defaultdict(list))
    for key, f in zip(refs["fill_keys"], refs["fills"]):
        symbol, r, hour = str(key).split("|")
        if r != rule or f[0] == 0:
            continue
        hourly[symbol].append(np.asarray(f, dtype=float))
        if strata_by_hour and (symbol, hour) in strata_by_hour:
            by_stratum[symbol][strata_by_hour[(symbol, hour)]].append(np.asarray(f, dtype=float))
    flows = market_flows(scale)
    out = {}
    for symbol, hours in sorted(hourly.items()):
        a = honest_statistics(hours, flows[symbol])
        strata_out = {}
        for k, rows in sorted(by_stratum[symbol].items()):
            b = honest_statistics(rows, flows[symbol])
            strata_out[str(k)] = {**b, **bound_for(b)} if len(rows) >= MIN_STRATUM_HOURS else b
        out[symbol] = {**a, **bound_for(a), "strata": strata_out,
                       "applied": applied(strata_out, len(strata().get(SYMBOLS[symbol], [])) if strata_by_hour else 0)}
    return out


def applied(strata_out: dict, count: int) -> dict:
    """The bound each of `count` strata's hours are held to: its own, or the nearest more volatile stratum's, as
    {stratum: {"from": the stratum that set it, "catches_bps": the bound}}; a stratum with none is left out."""
    out = {}
    for k in range(count):
        source = next((j for j in range(k, count) if "catches_bps" in strata_out.get(str(j), {})), None)
        if source is not None:
            out[str(k)] = {"from": str(source), "catches_bps": strata_out[str(source)]["catches_bps"]}
    return out

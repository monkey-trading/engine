"""The crypto price tolerance, from how far honest quotes sit from what an observer and a voter can check.

`derive/quotes.py` gives each vantage point's distance from the node's logged quotes at the same timestamps.
`derive/references.py` gives, for each window, each logged quote's distance outside its source's published trade
range. Both are honest distances, because the node logged what the venues sent.

A rule's tolerance must exceed the largest honest distance that the rule sees, or an honest quote fails a vote. A
skewed quote gets room equal to that tolerance plus the distance from the quote to the farther edge of the range.

`derive/references.py` records each hour's Parkinson volatility. The module classifies each hour into the cap
study's strata by comparing that volatility with the strata edges in the rogue-operator study's
`research/rogue-operator/data/derived/sample.json`. The edges come from a year of BTC-USD, ETH-USD and SOL-USD
candles. `group` reports three bands of hours: all, the calm half, and the top 1%. `aggregate` and `applied` report
the strata that they have data for, numbered 0 to 4.

This module also sets the hourly fill test's bound for each market and stratum. In this module, a bound is the limit
that an hour's fill statistic must stay under. It does not fetch data or write
results. `run.py` calls it, and `derive/quotes.py` and `derive/references.py` produce its inputs.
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
    """Returns the upper edge of the bin, rounded to two places, in which a histogram reaches quantile `q`.

    The result is NaN for an empty histogram.
    """
    n = hist.sum()
    if n == 0:
        return math.nan
    i = int(np.searchsorted(np.cumsum(hist), q * n, side="left"))
    return round(float(bins[i + 1]), 2)


def largest(hist: np.ndarray, bins: np.ndarray) -> float:
    """Returns the upper edge of the last bin that has a count, rounded to two places, or NaN when all are empty."""
    nonzero = np.nonzero(hist)[0]
    return round(float(bins[nonzero[-1] + 1]), 2) if len(nonzero) else math.nan


def strata(path: Path = SAMPLE) -> dict[str, list[tuple[float, float]]]:
    """Returns each market's strata as (lowest, highest) volatility pairs, from the rogue-operator sample."""
    sample = json.loads(path.read_text())
    return {m: [(s["vol_from"], s["vol_to"]) for s in v["strata"]] for m, v in sample["markets"].items()}


def stratum_shares(path: Path = SAMPLE) -> dict[str, list[float]]:
    """Returns each market's share of the year's hours in each stratum.

    The strata are the calm half, the next 30%, 15% and 4%, and the top 1%.
    """
    sample = json.loads(path.read_text())
    return {m: [s["rank_to"] - s["rank_from"] for s in v["strata"]] for m, v in sample["markets"].items()}


def stratum_of(vol: float, edges: list[tuple[float, float]]) -> int | None:
    """Returns the index of the stratum that holds the volatility `vol`, or None when `vol` is not finite.

    The year's strata are contiguous and ascending. A volatility above the last stratum's upper edge gets the last
    stratum.
    """
    if not math.isfinite(vol):
        return None
    for i, (_, hi) in enumerate(edges):
        if vol <= hi:
            return i
    return len(edges) - 1


def hour_strata(refs) -> dict[tuple[str, str], int]:
    """Returns the stratum of each (symbol, hour) that `refs` has a volatility for."""
    edges = strata()
    out = {}
    for key, vol in zip(refs["vol_keys"], refs["vol"]):
        symbol, hour = str(key).split("|")
        s = stratum_of(float(vol), edges[SYMBOLS[symbol]])
        if s is not None:
            out[(symbol, hour)] = s
    return out


def group(keys, arrays, stratum_by_hour, symbol_at: int):
    """Sums each array's rows over hours, by the key without its hour and by the hour's stratum.

    The last key part is the hour. The bands are `all`, `calm` (the quietest half of the year's hours) and `top 1%`.
    The `all` band exists for every key. A key has a `calm` or `top 1%` band only when at least one of its hours
    falls in that stratum. `symbol_at` is the index of the symbol in the key, which is used to find the hour's
    stratum.
    """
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
    """Returns every table that the tolerance stage reports, read from the two derived files.

    The result has these entries.
    - `observers`: the observers' distances.
    - `rules`: each rule's distances and room.
    - `proposal`: the proposed tolerance.
    - `aggregate`: the hourly fill test's bounds, for launch flow and for ten times launch flow.
    - `fill_test_rule` and `fill_test_empty`: the fill test's reference window and each window's empty share.
    - `hours`: the stratum of each symbol and hour.
    - `trade_gaps`: the gaps between published trades.
    - `halts`: the hours that a halt overlaps.
    - `largest_outside_halts`: each trade rule's largest distance outside the range, leaving out the halt hours.
    """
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


# A gap of this many milliseconds or more between a venue's published trades counts as a halt, not a quiet market.
HALT_MS = 300_000


def halt_hours(refs) -> set[tuple[str, str, str]]:
    """Returns the (market, venue, hour) triples whose hour a halt overlaps.

    A halt is a gap of `HALT_MS` or more between the venue's published trades of the market. A halt that starts in
    an earlier hour counts for the hours that it overlaps. `derive/references.py` records the gaps. The result is
    empty when the file has no gaps.
    """
    if "gap_keys" not in refs.files:
        return set()
    return {tuple(str(key).split("|")) for key, gap in zip(refs["gap_keys"], refs["gaps"]) if gap >= HALT_MS}


def trade_gaps(refs) -> list[dict]:
    """Returns, for each venue and market, the longest time in seconds without a published trade.

    Each row gives that time over every fetched hour (`longest_s`), and over the hours in which no halt occurs
    (`longest_outside_halts_s`).
    """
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
    """Returns each trade rule's largest honest distance outside the range, by market and source.

    The distance is taken over the hours in which no halt of the source's venue occurs (`halt_hours`).
    """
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
    """Returns whether the whole pipeline can run on a reference rule.

    The hourly fill test (`fill_test` in `derive/references.py`) takes its statistics from a window of published
    trades, so a candle rule has none.
    """
    return rule.startswith("trades±")


def propose(rules: list[dict], max_empty: float = 0.01) -> dict:
    """Returns crypto's proposed tolerance, its rule and its room, or an empty dictionary when no rule qualifies.

    A rule qualifies when it meets three conditions. It is a supported trade-range rule (`supported`). It has rows
    for every market and source in the recording. Its windows are empty for at most `max_empty` of the quotes in
    each row. Of the rules that qualify, the proposal is the one that leaves a skew the least room. A rule's
    tolerance is its largest honest distance outside the range, rounded up to a whole bp. Its room is that
    tolerance plus the largest median room among its rows.
    """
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
    """Returns a trade window rule's half-width in milliseconds. For example, `trades±5s` is 5,000."""
    return int(rule.removeprefix("trades±").removesuffix("s")) * 1000


def propose_fill_window(refs, max_empty: float = 0.01) -> tuple[str | None, dict]:
    """Returns the hourly fill test's reference window, which is chosen apart from the per-quote rule.

    The window is the shortest window of both venues' trades that holds a trade for all but `max_empty` of each
    market's timestamps. The share is counted against the widest window's timestamps. A timestamp whose window holds
    no trade is left out of its hour's statistic, so the test cannot see a skew there. A shorter window follows the
    index more closely, so honest hours vary less and the bound is tighter.

    Returns the rule, or None when no window qualifies, and each window's empty share by market.
    """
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
    """Returns each crypto market's client flow at `scale` times launch flow, keyed by base symbol.

    The flow is the rogue-operator study's fill sizes applied to the cap study's flow, from
    `research/rogue-operator/model/flow.py`. The function loads that module by path.
    """
    import importlib.util

    path = Path(__file__).resolve().parents[2] / "rogue-operator" / "model" / "flow.py"
    spec = importlib.util.spec_from_file_location("rogue_flow", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return {m.split("-")[0]: f for m, f in module.market_flows(scale).items()}


def fills_per_hour(scale: float = 1.0) -> dict[str, float]:
    """Returns each crypto market's client fills for one hour at `scale` times launch flow."""
    return {s: f.fills_per_second * 3600 for s, f in market_flows(scale).items()}


def effective_fills(fills: float, mean_size: float, second_moment: float, window_h: float = 1.0) -> float:
    """Returns how many equally weighted, independent fills a window's notional-weighted mean is worth.

    Fills within one `INDEPENDENT_FILL_S` slot share an index error, so each slot weighs the notional that its fills
    carry. The window holds K slots, and K is `window_h * 3600 / INDEPENDENT_FILL_S`. Take `fills` spread at random
    over the K slots, with sizes of mean m and second moment m2. The result is K / (1 + K m2 / (fills m^2)).
    """
    slots = window_h * 3600 / INDEPENDENT_FILL_S
    return slots / (1 + slots * second_moment / (fills * mean_size * mean_size))


# The number of honest failures a year that the bound allows across the three crypto markets' hours. The bound is
# one-sided.
FALSE_FAILURES_PER_YEAR = 1.0
# Fills closer together than this many seconds share one index error. An hour therefore holds at most 3600 divided
# by this many independent fills.
INDEPENDENT_FILL_S = 10


def z_for(false_failures_per_year: float, markets: int = 3, window_h: float = 1.0) -> float:
    """Returns the one-sided normal quantile for `false_failures_per_year` across `markets` markets' windows.

    Each window is `window_h` hours long. The function finds the quantile by bisection.
    """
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
    """Returns the fill test's bound over windows of `window_h` hours for one market's honest statistics.

    The statistics come from `honest_statistics`. The bound is the honest hours' mean plus `z` standard deviations
    of a window's statistic. Here `z` is the quantile that `z_for` returns.

    The standard deviation combines two parts. One is the spread of the honest hourly means, which stays whole for
    longer windows because it may not average out. The other is the sampling noise of the window's fills.

    The result also gives `failures_if_spread_wider`. That is how many times as often honest windows fail the
    bound if the true spread of hourly means is `WIDER_SPREAD` times the measured one.
    """
    independent = effective_fills(a["fills_per_hour"] * window_h, a["mean_fill"], a["fill_second_moment"], window_h)
    z = z_for(FALSE_FAILURES_PER_YEAR, window_h=window_h)
    sampling = a["sd_size_bps"] ** 2 / independent
    headroom = z * math.sqrt(a["hourly_spread_bps"] ** 2 + sampling)
    wider = headroom / math.sqrt((WIDER_SPREAD * a["hourly_spread_bps"]) ** 2 + sampling)
    return {"window_h": window_h, "independent_fills": independent, "z": z, "headroom_bps": headroom,
            "catches_bps": a["hourly_mean_size_bps"] + headroom,
            "failures_if_spread_wider": math.erfc(wider / math.sqrt(2)) / math.erfc(z / math.sqrt(2))}


# The factor by which the true spread of hourly means may exceed the measured one. Each bound's failure rate is
# reported against a spread that wide.
WIDER_SPREAD = 1.25


# The number of hours that a volatility stratum needs before it takes a bound of its own. With fewer hours, the
# spread of its hourly means is too rough to set a bound. Its hours then use the bound of the nearest more volatile
# stratum that has one, and they are untested when no such stratum exists.
MIN_STRATUM_HOURS = 10


def honest_statistics(hours: list[np.ndarray], flow) -> dict:
    """Returns the fill test's honest statistics over some hours' rows.

    The rows come from `fill_stats` in `derive/references.py`.

    The statistics are the distance's mean and standard deviation over every timestamp (`mean_bps`, `sd_bps`). They
    include the standard deviation of its size (`sd_size_bps`). They include the hourly means of its size, and
    their mean, spread and largest value (`hourly_mean_size_bps`, `hourly_spread_bps`, `largest_hourly_size_bps`).
    They also include the flow's fills.
    """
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
    """Returns the hourly fill test's bound for each market, from the honest log.

    The log comes from `fill_test` in `derive/references.py`. The statistic of an hour is the mean size of the
    index's distance from the mean trade, over the hour's fills, weighted by notional. A skew in either direction
    raises it, so no fill offsets another, and that includes the signer's own fills.

    The bound comes from `bound_for`, applied to one hour's statistic. It is the honest hours' mean plus `z`
    standard deviations of an hour's statistic. Here `z` is the quantile that `z_for(FALSE_FAILURES_PER_YEAR)`
    returns. The standard deviation combines the spread of the honest hourly means with
    the sampling noise of an hour's fills. The number of independent fills is `effective_fills` for the flow's
    sizes. With fewer than two hours, the spread is unknown, and the bound is NaN.

    The distance widens as the price moves faster, so the function also sets a bound for each volatility stratum
    (`strata`). A stratum with `MIN_STRATUM_HOURS` hours or more takes a bound from its own hours. That bound applies
    to an hour whose published trades put it in that stratum. A stratum with fewer hours takes the bound of the
    nearest more volatile stratum that has one. A stratum more volatile than every stratum with a bound has none,
    and its hours are untested. The `applied` entry gives the result for each stratum. The pooled bound uses every
    hour of the market that has at least one counted timestamp under the rule.
    """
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
    """Returns the bound that each of `count` strata's hours are held to.

    A stratum is held to its own bound, or to the bound of the nearest more volatile stratum that has one. The result
    maps each stratum to {"from": the stratum that set the bound, "catches_bps": the bound}. A stratum with no bound
    is left out.
    """
    out = {}
    for k in range(count):
        source = next((j for j in range(k, count) if "catches_bps" in strata_out.get(str(j), {})), None)
        if source is not None:
            out[str(k)] = {"from": str(source), "catches_bps": strata_out[str(source)]["catches_bps"]}
    return out

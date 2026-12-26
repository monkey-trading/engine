"""How far each logged quote sits outside the range of its source's published trades around its time.

#1676's rule 2 fails a quote that is more than the tolerance outside the range of its source's published history
within a window of the quote's effective time. For crypto that history is the venue's trades (`fetch/history.py`)
and the one-minute candles they make, and, for Kraken, its own published one-minute candles as saved while they
were served (`fetch/kraken_ohlc.py`). For every logged quote this records, for each window, the distance outside
the trade range in bps (zero inside it) and whether the window held no trade at all, which leaves the rule no
answer; and the same against the one-minute candle that holds the quote's time. An honest quote's distance is how
much tolerance the rule needs so that no honest quote fails.

Usage: python -I derive/references.py <node log dir> <raw dir> <out dir> [--until YYYYmmddHH]

`--until` leaves out every command from that hour on, the recording's end; the log is read an hour at a time
(`derive/quotes.py`, `stream`).

Writes `<out>/references.npz`: for every (market, source, rule) and hour a histogram of the distance
(`quotes.BINS`), the counts of quotes and of empty windows, and the count, sum and sum of squares of each quote's
signed distance from the window's mean trade; for every (market, source, rule) and band of hours (`all`, `calm` and
`top 1%`, as `model/tolerance.py` groups them) a histogram of the room the range leaves (the farther of its two edges
from the quote, in bps, which a skewed quote can use beside the tolerance), kept by band since its hourly histograms
would fill tens of megabytes; the hourly fill test's statistic on
the honest log (`fill_test`); each hour's Parkinson volatility from its Coinbase trades; and the longest each venue
went without a published trade of each market in each fetched hour (`gaps`). Each hour's quotes of a
market and source are taken at once, the windows' extremes from a sparse table and their mean from a cumulative sum.
"""

import gzip
import json
import sys
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from derive.quotes import BINS, MARKETS, hour_of, stream, until_of  # noqa: E402
from model import tolerance  # noqa: E402

WINDOWS_MS = (1_000, 2_000, 5_000, 10_000, 30_000)
SYMBOL = {"BTC": "BTC-USD", "ETH": "ETH-USD", "SOL": "SOL-USD"}


def trades(raw: Path, venue: str, market: str, hour: str):
    path = raw / "history" / venue / market / f"{hour}.jsonl.gz"
    if not path.exists():
        return None
    with gzip.open(path, "rt") as fh:
        rows = [json.loads(line) for line in fh]
    if not rows:
        return np.zeros(0, dtype=np.int64), np.zeros(0)
    arr = np.array(rows, dtype=float)
    return arr[:, 0].astype(np.int64), arr[:, 1]


KRAKEN_PAIRS = {"XBTUSD": "BTC", "ETHUSD": "ETH", "SOLUSD": "SOL"}


def kraken_candles(directory: Path) -> dict[tuple[str, int], tuple[float, float]]:
    """Kraken's published one-minute candles as saved (`fetch/kraken_ohlc.py`): (symbol, minute ms) to (low, high), a
    later save of a minute replacing an earlier one, since the newest minute of a save was still running."""
    out = {}
    for path in sorted(directory.glob("kraken-ohlc-*.json.gz"), key=lambda p: int(p.stem.split("-")[-1].split(".")[0])):
        symbol = KRAKEN_PAIRS[path.name.split("-")[2]]
        with gzip.open(path, "rt") as fh:
            result = json.load(fh)["result"]
        rows = next(v for k, v in result.items() if k != "last")
        for row in rows:
            out[(symbol, int(row[0]) * 1000)] = (float(row[3]), float(row[2]))
    return out


def outside(mid: float, lo: float, hi: float) -> float:
    return max(lo - mid, mid - hi, 0.0) / mid * 1e4


def parkinson(prices: np.ndarray) -> float:
    """An hour's Parkinson volatility from its trades' high and low, as the rogue-operator study ranks hours."""
    return float(np.log(prices.max() / prices.min()) / np.sqrt(4 * np.log(2))) if len(prices) > 1 else float("nan")


def bin_of(value: float) -> int:
    return int(np.searchsorted(BINS, value, side="right")) - 1


class Ranges:
    """Minimum, maximum and mean of `prices[a:b]` for many ranges at once: a sparse table for the extremes and a
    cumulative sum for the mean."""

    def __init__(self, prices: np.ndarray):
        self.lo, self.hi = [prices], [prices]
        width = 1
        while 2 * width <= len(prices):
            self.lo.append(np.minimum(self.lo[-1][:-width], self.lo[-1][width:]))
            self.hi.append(np.maximum(self.hi[-1][:-width], self.hi[-1][width:]))
            width *= 2
        self.sums = np.concatenate([[0.0], np.cumsum(prices)])

    def query(self, a: np.ndarray, b: np.ndarray):
        """For ranges with a < b."""
        k = np.floor(np.log2(b - a)).astype(int)
        width = 1 << k
        lo = np.empty(len(a))
        hi = np.empty(len(a))
        for level in np.unique(k):
            m = k == level
            lo[m] = np.minimum(self.lo[level][a[m]], self.lo[level][b[m] - width[m]])
            hi[m] = np.maximum(self.hi[level][a[m]], self.hi[level][b[m] - width[m]])
        return lo, hi, (self.sums[b] - self.sums[a]) / (b - a)


def tally(hist, room, counts, k, mid, lo, hi, empty):
    """Adds quotes' distances outside [lo, hi] and the room the range leaves, empty windows counted apart."""
    counts[k] += (len(mid), int(empty.sum()))
    m, lo, hi = mid[~empty], lo[~empty], hi[~empty]
    hist[k] += np.histogram(np.maximum(np.maximum(lo - m, m - hi), 0.0) / m * 1e4, BINS)[0]
    room[k] += np.histogram(np.maximum(np.maximum(hi - m, m - lo), 0.0) / m * 1e4, BINS)[0]


def totals():
    """The running totals `compare` adds to: the distance and room histograms, the counts of quotes and empty
    windows, each quote's signed distance from the window's mean trade in bps (count, sum, sum of squares), and each
    hour's volatility."""
    return (defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),
            defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),  # the farther of the range's two edges
            defaultdict(lambda: np.zeros(2, dtype=np.int64)),
            defaultdict(lambda: np.zeros(3)),
            {})


def compare(quotes, raw: Path, candles: dict | None = None, into=None):
    """Adds `quotes` to the totals `into` (new ones unless given), and returns them."""
    hist, room, counts, bias, vol = into if into is not None else totals()
    groups = defaultdict(list)
    for _, market, source, ts, mid in quotes:
        groups[(hour_of(ts), MARKETS[market], source)].append((ts, mid))
    published = {}
    if candles:
        for (symbol, minute), (lo, hi) in sorted(candles.items()):
            published.setdefault(symbol, ([], [], []))
            published[symbol][0].append(minute)
            published[symbol][1].append(lo)
            published[symbol][2].append(hi)
        published = {s: tuple(np.array(v) for v in vals) for s, vals in published.items()}
    for (hour, symbol, source), rows in sorted(groups.items()):
        history = trades(raw, source, SYMBOL[symbol], hour)
        if history is None:
            continue  # not fetched: no answer yet, unlike a fetched hour with no trade, whose windows are all empty
        stamps, prices = history
        if source == "coinbase" and len(stamps):
            start = int(datetime.strptime(hour, "%Y%m%d%H").replace(tzinfo=timezone.utc).timestamp() * 1000)
            inside = (stamps >= start) & (stamps < start + 3_600_000)
            vol[(symbol, hour)] = parkinson(prices[inside])
        arr = np.array(rows)
        ts, mid = arr[:, 0].astype(np.int64), arr[:, 1]
        ranges = Ranges(prices) if len(prices) else None
        windows = [(f"trades±{w // 1000}s", ts - w, ts + w + 1) for w in WINDOWS_MS]
        minute = ts - ts % 60_000
        windows.append(("candle 1m", minute, minute + 60_000))
        for rule, lo_t, hi_t in windows:
            a = np.searchsorted(stamps, lo_t, side="left")
            b = np.searchsorted(stamps, hi_t, side="left")
            empty = a >= b
            lo, hi, mean = np.zeros(len(ts)), np.zeros(len(ts)), np.zeros(len(ts))
            if (~empty).any():
                lo[~empty], hi[~empty], mean[~empty] = ranges.query(a[~empty], b[~empty])
            k = (symbol, source, rule, hour)
            tally(hist, room, counts, k, mid, lo, hi, empty)
            if rule.startswith("trades"):
                signed = (mid[~empty] - mean[~empty]) / mid[~empty] * 1e4
                bias[k] += (len(signed), signed.sum(), (signed * signed).sum())
        if source == "kraken" and symbol in published:
            minutes, lows, highs = published[symbol]
            i = np.searchsorted(minutes, minute)
            found = (i < len(minutes)) & (minutes[np.minimum(i, len(minutes) - 1)] == minute)
            j = np.minimum(i, len(minutes) - 1)
            tally(hist, room, counts, (symbol, source, "Kraken's published candle 1m", hour), mid,
                  np.where(found, lows[j], 0.0), np.where(found, highs[j], 0.0), ~found)
    return hist, room, counts, bias, vol


MOMENTUM_MS = 5_000
# The fill test chooses its own window among the trade windows (`model/tolerance.py`, `propose_fill_window`).
FILL_WINDOWS_MS = WINDOWS_MS


def fill_test(quotes, indices, raw: Path):
    """`FillRows` and `fill_stats` over a list of quotes in log order and the logged index at each."""
    rows = FillRows()
    rows.add(quotes, indices)
    return fill_stats(rows.arrays(), raw)


class FillRows:
    """Each market's (command ms, logged index) at every logged quote whose index is set, fed in log order, kept as
    arrays a batch at a time."""

    def __init__(self):
        self.parts = defaultdict(list)

    def add(self, quotes, indices):
        rows = defaultdict(list)
        for (cmd_ms, market, _, _, _), index in zip(quotes, indices):
            if index == index:  # not NaN
                rows[market].append((cmd_ms, index))
        for market, values in rows.items():
            arr = np.array(values)
            self.parts[market].append((arr[:, 0].astype(np.int64), arr[:, 1]))

    def arrays(self) -> dict:
        """Each market's times and indices, in log order, so sorted by time."""
        return {market: (np.concatenate([t for t, _ in parts]), np.concatenate([i for _, i in parts]))
                for market, parts in self.parts.items()}


def fill_stats(rows: dict, raw: Path):
    """The hourly fill test's statistic on honest data. At each logged quote's command stamp, as a fill's moment,
    the logged index's signed distance from the mean of both venues' trades within each window, and the same signed
    by a fill's direction, taken as the index's move over the `MOMENTUM_MS` before, the direction a client chasing
    the price trades in. Per (market, window, hour): count, sum and sum of squares of the distance, the sum and
    sum of squares of the direction-signed distance, and the sum of the distance's size, which the proposed test
    averages. `rows` holds each market's command stamps and logged indices, sorted by stamp (`FillRows`)."""
    stats = defaultdict(lambda: np.zeros(6))
    for market, (times, index) in rows.items():
        before = np.searchsorted(times, times - MOMENTUM_MS, side="right") - 1
        has_before = before >= 0
        direction = np.where(has_before, np.sign(index - index[np.maximum(before, 0)]), 0.0)
        starts = times - times % 3_600_000
        for start in np.unique(starts):
            hour = hour_of(int(start))
            parts = [trades(raw, v, SYMBOL[MARKETS[market]], hour) for v in ("coinbase", "kraken")]
            if any(p is None for p in parts):
                continue
            stamps = np.concatenate([p[0] for p in parts])
            prices = np.concatenate([p[1] for p in parts])
            order = np.argsort(stamps, kind="stable")
            stamps, prices = stamps[order], prices[order]
            if len(stamps) == 0:
                continue
            sums = np.concatenate([[0.0], np.cumsum(prices)])
            sel = (starts == start) & has_before
            t, x, d = times[sel], index[sel], direction[sel]
            for w in FILL_WINDOWS_MS:
                a = np.searchsorted(stamps, t - w, side="left")
                b = np.searchsorted(stamps, t + w + 1, side="left")
                ok = a < b
                reference = (sums[b[ok]] - sums[a[ok]]) / (b[ok] - a[ok])
                e = (x[ok] - reference) / reference * 1e4
                signed = e * d[ok]
                stats[(MARKETS[market], f"trades±{w // 1000}s", hour)] += (
                    len(e), e.sum(), (e * e).sum(), signed.sum(), (signed * signed).sum(), np.abs(e).sum())
    return stats


def gaps(raw: Path) -> dict[tuple[str, str, str], int]:
    """The longest time, in ms, each venue went without a published trade of a market in each fetched hour: the
    largest gap between consecutive trades that overlaps the hour, over the trades of each run of consecutive fetched
    hours together, so a gap across an hour's boundary counts whole. A gap reaching past a run, before its first trade
    or after its last, is not seen: an hour not fetched leaves no coverage to measure across."""
    hours = defaultdict(list)
    for path in sorted((raw / "history").glob("*/*/*.jsonl.gz")):
        hours[(path.parent.name, path.parent.parent.name)].append(path.name.split(".")[0])

    def start_of(hour: str) -> int:
        return int(datetime.strptime(hour, "%Y%m%d%H").replace(tzinfo=timezone.utc).timestamp() * 1000)

    out = {}
    for (market, venue), names in sorted(hours.items()):
        runs, run = [], []
        for hour in sorted(names):
            if run and start_of(hour) - start_of(run[-1]) != 3_600_000:
                runs.append(run)
                run = []
            run.append(hour)
        runs.append(run)
        for run in runs:
            parts = [trades(raw, venue, market, hour) for hour in run]
            stamps = np.unique(np.concatenate([p[0] for p in parts if p is not None and len(p[0])] or [np.zeros(0)]))
            if len(stamps) < 2:
                continue
            for hour in run:
                start = start_of(hour)
                overlap = (stamps[1:] > start) & (stamps[:-1] < start + 3_600_000)
                out[(market, venue, hour)] = int(np.diff(stamps)[overlap].max()) if overlap.any() else 0
    return out


def room_by_band(room: dict, vol: dict) -> dict:
    """The room histograms summed over hours into the bands `tolerance.summarise` reports, by each hour's stratum
    from its volatility: (market, source, rule, band) to a histogram."""
    keys = sorted(room)
    vol_keys = sorted(vol)
    by_hour = tolerance.hour_strata({"vol_keys": ["|".join(k) for k in vol_keys], "vol": [vol[k] for k in vol_keys]})
    grouped = tolerance.group(["|".join(k) for k in keys], [np.array([room[k] for k in keys])], by_hour, 0)
    return {key: arrays[0] for key, arrays in grouped.items()}


def main(log_dir: Path, raw: Path, out: Path, until_ms: int | None = None):
    candles = kraken_candles(raw / "local" / "ohlc")
    hist, room, counts, bias, vol = into = totals()
    rows = FillRows()
    read = stream(log_dir, until_ms, lambda quotes, _: compare(quotes, raw, candles, into), rows.add)
    fills = fill_stats(rows.arrays(), raw)
    fill_keys = sorted(fills)
    keys = sorted(counts)
    vol_keys = sorted(vol)
    gap = gaps(raw)
    gap_keys = sorted(gap)
    bands = room_by_band(room, vol)
    band_keys = sorted(bands)
    out.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(
        out / "references.npz",
        keys=np.array(["|".join(k) for k in keys]),
        hist=np.array([hist[k] for k in keys]),
        room_keys=np.array(["|".join(k) for k in band_keys]),
        room=np.array([bands[k] for k in band_keys]),
        counts=np.array([counts[k] for k in keys]),
        bias=np.array([bias[k] for k in keys]),
        fill_keys=np.array(["|".join(k) for k in fill_keys]),
        fills=np.array([fills[k] for k in fill_keys]),
        vol_keys=np.array(["|".join(k) for k in vol_keys]),
        vol=np.array([vol[k] for k in vol_keys]),
        gap_keys=np.array(["|".join(k) for k in gap_keys]),
        gaps=np.array([gap[k] for k in gap_keys], dtype=np.int64),
        bins=BINS,
    )
    print(json.dumps({"quotes": read, "keys": len(keys)}))


if __name__ == "__main__":
    until, args = until_of(sys.argv[1:])
    main(Path(args[0]), Path(args[1]), Path(args[2]), until)

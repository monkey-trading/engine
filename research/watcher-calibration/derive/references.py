"""Measures how far each logged quote sits outside the range of its source's published trades around its time.

A rule of the price vote tests each quote against its source's published history (`model/tolerance.py`). The rule looks
at a window around the quote's effective time. It fails the quote when the quote is more than the tolerance outside the
range of the history in that window. For crypto, that history is the venue's trades (`fetch/history.py`) and the
one-minute candles that the trades make. For Kraken it also includes Kraken's own one-minute candles, saved while the
endpoint served them (`fetch/kraken_ohlc.py`).

For every logged quote and each window, the script records the distance outside the trade range, in basis points. The
distance is zero inside the range. The script also records whether the window held no trade at all, in which case the
rule gives no answer. It records the same for the one-minute candle that holds the quote's time. An honest quote's
distance is the tolerance that the rule needs so that the honest quote does not fail.

Usage: python -I derive/references.py <node log dir> <raw dir> <out dir> [--until YYYYmmddHH]

`--until` leaves out every command timestamped in that hour or later, because the recording ends there. The script reads
the log an hour at a time (`stream` in `derive/quotes.py`).

Writes `<out>/references.npz`. It holds these arrays.

- For every market, source, rule and hour, a histogram of the distance (`quotes.BINS`) and the counts of quotes and of
  empty windows. For the trade windows it also holds the count, the sum and the sum of squares of each quote's signed
  distance from the window's mean trade.
- For every market, source and rule, and for each band of hours, a histogram of the room that the range leaves. The
  bands are `all`, `calm` and `top 1%`, as `model/tolerance.py` groups them. Each hour is in `all`, and in `calm` or
  `top 1%` by its volatility stratum, so the bands do not partition the hours. The room is the distance from the quote
  to the farther of the range's two edges, in basis points. A skewed quote can use the room beside the tolerance. The
  histograms are stored by band because the hourly histograms would fill tens of megabytes.
- The hourly fill test's statistic on the honest log (`fill_stats`).
- Each hour's Parkinson volatility from its Coinbase trades.
- The longest time that each venue went without a published trade of each market in each fetched hour (`gaps`).

The script processes each hour's quotes of one market and source at once. It takes the windows' extremes from a sparse
table and their mean from a cumulative sum.

The script does not fetch the trades or the candles. `fetch/history.py` fetches the trades and `fetch/kraken_ohlc.py`
saves Kraken's candles. It does not choose a tolerance. `model/tolerance.py` does that.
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
    """Returns the timestamps in milliseconds and the prices of a venue's trades of a market in an hour, as two arrays.

    Returns None when the hour's file was not fetched. Returns two empty arrays when the file holds no trade.
    """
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
    """Returns Kraken's published one-minute candles as saved (`fetch/kraken_ohlc.py`), as a mapping from the symbol and
    the minute in milliseconds to the candle's low and high.

    The saved files are read in order of their save time. A later save of a minute replaces an earlier one, because the
    newest minute of a save was still running when it was saved.
    """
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
    """Returns the distance of `mid` outside the range from `lo` to `hi`, in basis points of `mid`. The distance is zero
    inside the range.
    """
    return max(lo - mid, mid - hi, 0.0) / mid * 1e4


def parkinson(prices: np.ndarray) -> float:
    """Returns an hour's Parkinson volatility from the high and the low of its trades, or NaN with fewer than two
    trades.

    The rogue-operator study ranks hours by the same measure (`research/rogue-operator/derive/sample.py`).
    """
    return float(np.log(prices.max() / prices.min()) / np.sqrt(4 * np.log(2))) if len(prices) > 1 else float("nan")


def bin_of(value: float) -> int:
    return int(np.searchsorted(BINS, value, side="right")) - 1


class Ranges:
    """Computes the minimum, maximum and mean of `prices[a:b]` for many ranges at once.

    A sparse table gives the extremes, and a cumulative sum gives the mean.
    """

    def __init__(self, prices: np.ndarray):
        self.lo, self.hi = [prices], [prices]
        width = 1
        while 2 * width <= len(prices):
            self.lo.append(np.minimum(self.lo[-1][:-width], self.lo[-1][width:]))
            self.hi.append(np.maximum(self.hi[-1][:-width], self.hi[-1][width:]))
            width *= 2
        self.sums = np.concatenate([[0.0], np.cumsum(prices)])

    def query(self, a: np.ndarray, b: np.ndarray):
        """Returns the minimum, maximum and mean of each range from `a` up to but not including `b`.

        Every range must have `a < b`.
        """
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
    """Adds the distances of quotes outside [lo, hi] to `hist`, and the room that the range leaves to `room`.

    Quotes whose window is empty are counted apart in `counts` and left out of both histograms.
    """
    counts[k] += (len(mid), int(empty.sum()))
    m, lo, hi = mid[~empty], lo[~empty], hi[~empty]
    hist[k] += np.histogram(np.maximum(np.maximum(lo - m, m - hi), 0.0) / m * 1e4, BINS)[0]
    room[k] += np.histogram(np.maximum(np.maximum(hi - m, m - lo), 0.0) / m * 1e4, BINS)[0]


def totals():
    """Returns the running totals that `compare` adds to, as a tuple of five items in this order.

    - The histogram of distances.
    - The histogram of room.
    - The counts of quotes and of empty windows.
    - The count, the sum and the sum of squares of each quote's signed distance from the window's mean trade, in basis
      points.
    - Each hour's volatility.
    """
    return (defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),
            defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),  # Room is the distance to the farther edge.
            defaultdict(lambda: np.zeros(2, dtype=np.int64)),
            defaultdict(lambda: np.zeros(3)),
            {})


def compare(quotes, raw: Path, candles: dict | None = None, into=None):
    """Adds `quotes` to the totals `into` and returns them.

    `into` is a new set of totals when it is not given. `candles` is Kraken's published candles, from `kraken_candles`.
    """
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
            # The hour's trades were not fetched, so the quotes have no answer yet.
            # A fetched hour with no trade differs, because all of its windows are empty.
            continue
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
# The hourly fill test chooses its own window among the trade windows. `propose_fill_window` in `model/tolerance.py`
# makes the choice.
FILL_WINDOWS_MS = WINDOWS_MS


def fill_test(quotes, indices, raw: Path):
    """Returns `fill_stats` for a list of quotes in log order.

    `indices` holds the logged index at each quote. `FillRows` collects the quotes and their indices.
    """
    rows = FillRows()
    rows.add(quotes, indices)
    return fill_stats(rows.arrays(), raw)


class FillRows:
    """Collects each market's command timestamp and logged index for every logged quote whose index is set.

    The quotes are fed in log order a batch at a time. The class stores each market's (timestamp, index) pairs as
    arrays.
    """

    def __init__(self):
        self.parts = defaultdict(list)

    def add(self, quotes, indices):
        rows = defaultdict(list)
        for (cmd_ms, market, _, _, _), index in zip(quotes, indices):
            if index == index:  # The index is set when it is not NaN.
                rows[market].append((cmd_ms, index))
        for market, values in rows.items():
            arr = np.array(values)
            self.parts[market].append((arr[:, 0].astype(np.int64), arr[:, 1]))

    def arrays(self) -> dict:
        """Returns each market's timestamps and indices as arrays in log order, which is also sorted by timestamp."""
        return {market: (np.concatenate([t for t, _ in parts]), np.concatenate([i for _, i in parts]))
                for market, parts in self.parts.items()}


def fill_stats(rows: dict, raw: Path):
    """Returns the hourly fill test's statistic on honest data, for each market, window and hour.

    The function treats each logged quote's command timestamp as the moment of a fill. The distance is the logged
    index's signed distance, in basis points, from the mean of both venues' trades within each window. The function also
    multiplies the distance by a direction. The direction is the sign of the index's move over the `MOMENTUM_MS` before
    the command. It is the direction in which a client that chases the price trades.

    Each market, window and hour has six values.

    - The count of quotes.
    - The sum and the sum of squares of the distance.
    - The sum and the sum of squares of the direction-signed distance.
    - The sum of the absolute distance, which the proposed test averages.

    `rows` holds each market's command timestamps and logged indices, sorted by timestamp (`FillRows`). The statistic
    leaves out three kinds of quote. The first has no index `MOMENTUM_MS` earlier. The second is in an hour for which
    either venue's trades were not fetched. The third has a window that holds no trade.
    """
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
    """Returns the longest time, in milliseconds, that each venue went without a published trade of a market in each
    fetched hour, keyed by the market, the venue and the hour.

    The value is the largest gap between consecutive trades that overlaps the hour. The function joins the trades over
    each run of consecutive fetched hours, so a gap across the boundary of two hours counts whole. A gap that reaches
    past a run is not seen. Such a gap lies before the run's first trade or after its last. An hour that was not fetched
    leaves no coverage to measure across. A run with fewer than two distinct trade times gives no entries.
    """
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
    """Returns the room histograms summed over hours into the bands that `tolerance.summarise` reports.

    The result maps the market, source, rule and band to a histogram. Each hour is in the band `all`. It is also in
    `calm` or `top 1%` when its volatility stratum puts it there, so the bands do not partition the hours.
    """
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

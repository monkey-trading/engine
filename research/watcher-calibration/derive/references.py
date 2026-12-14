"""How far each logged quote sits outside the range of its source's published trades around its time.

#1676's rule 2 fails a quote that is more than the tolerance outside the range of its source's published history
within a window of the quote's effective time. For crypto that history is the venue's trades (`fetch/history.py`)
and the one-minute candles they make. For every logged quote this records, for each window, the distance outside
the trade range in bps (zero inside it) and whether the window held no trade at all, which leaves the rule no
answer; and the same against the one-minute candle that holds the quote's time. An honest quote's distance is how
much tolerance the rule needs so that no honest quote fails.

Usage: python -I derive/references.py <node log dir> <raw dir> <out dir>

Writes `<out>/references.npz`: for every (market, source, rule) and hour a histogram of the distance
(`quotes.BINS`), a histogram of the room the range leaves (the farther of its two edges from the quote, in bps,
which a skewed quote can use beside the tolerance), the counts of quotes and of empty windows, and the count, sum and
sum of squares of each quote's signed distance from the window's median trade; and each hour's Parkinson volatility
from its Coinbase trades.
"""

import gzip
import json
import sys
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from derive.quotes import BINS, MARKETS, hour_of, node_quotes  # noqa: E402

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


def outside(mid: float, lo: float, hi: float) -> float:
    return max(lo - mid, mid - hi, 0.0) / mid * 1e4


def parkinson(prices: np.ndarray) -> float:
    """An hour's Parkinson volatility from its trades' high and low, as the rogue-operator study ranks hours."""
    return float(np.log(prices.max() / prices.min()) / np.sqrt(4 * np.log(2))) if len(prices) > 1 else float("nan")


def bin_of(value: float) -> int:
    return int(np.searchsorted(BINS, value, side="right")) - 1


def compare(quotes, raw: Path):
    hist = defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64))
    room = defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64))  # the farther of the range's two edges
    counts = defaultdict(lambda: np.zeros(2, dtype=np.int64))  # quotes, empty windows
    # Each quote's signed distance from the median trade within the window, in bps: count, sum, sum of squares.
    bias = defaultdict(lambda: np.zeros(3))
    vol = {}
    by_hour = defaultdict(list)
    for q in quotes:
        by_hour[hour_of(q[3])].append(q)
    for hour, rows in sorted(by_hour.items()):
        cache = {}
        for _, market, source, ts, mid in rows:
            symbol = MARKETS[market]
            key = (source, symbol)
            if key not in cache:
                cache[key] = trades(raw, source, SYMBOL[symbol], hour)
                if source == "coinbase" and cache[key] is not None:
                    start = int(datetime.strptime(hour, "%Y%m%d%H").replace(tzinfo=timezone.utc).timestamp() * 1000)
                    stamps, prices = cache[key]
                    inside = (stamps >= start) & (stamps < start + 3_600_000)
                    vol[(symbol, hour)] = parkinson(prices[inside])
            history = cache[key]
            if history is None:
                continue
            stamps, prices = history
            for w in WINDOWS_MS:
                rule = f"trades±{w // 1000}s"
                k = (symbol, source, rule, hour)
                counts[k][0] += 1
                a, b = np.searchsorted(stamps, ts - w, side="left"), np.searchsorted(stamps, ts + w, side="right")
                if a >= b:
                    counts[k][1] += 1
                    continue
                window = prices[a:b]
                lo, hi = window.min(), window.max()
                hist[k][bin_of(outside(mid, lo, hi))] += 1
                room[k][bin_of(max(hi - mid, mid - lo, 0.0) / mid * 1e4)] += 1
                signed = (mid - float(np.median(window))) / mid * 1e4
                bias[k] += (1.0, signed, signed * signed)
            minute = ts - ts % 60_000
            a, b = np.searchsorted(stamps, minute, side="left"), np.searchsorted(stamps, minute + 60_000, side="left")
            k = (symbol, source, "candle 1m", hour)
            counts[k][0] += 1
            if a >= b:
                counts[k][1] += 1
                continue
            window = prices[a:b]
            lo, hi = window.min(), window.max()
            hist[k][bin_of(outside(mid, lo, hi))] += 1
            room[k][bin_of(max(hi - mid, mid - lo, 0.0) / mid * 1e4)] += 1
    return hist, room, counts, bias, vol


def main(log_dir: Path, raw: Path, out: Path):
    hist, room, counts, bias, vol = compare(node_quotes(log_dir), raw)
    keys = sorted(counts)
    vol_keys = sorted(vol)
    out.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(
        out / "references.npz",
        keys=np.array(["|".join(k) for k in keys]),
        hist=np.array([hist[k] for k in keys]),
        room=np.array([room[k] for k in keys]),
        counts=np.array([counts[k] for k in keys]),
        bias=np.array([bias[k] for k in keys]),
        vol_keys=np.array(["|".join(k) for k in vol_keys]),
        vol=np.array([vol[k] for k in vol_keys]),
        bins=BINS,
    )
    print(json.dumps({"keys": len(keys)}))


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))

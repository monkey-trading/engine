"""How far each vantage point's view of a venue sits from the quotes a node logged at the same stamps.

The node's log carries each venue quote it took as a `Prices` command: the market, the source, the mid and the
quote's effective time, the venue's own stamp or, for a quiet book, the venue's clock at an answered ping
(`crates/core/src/price.rs`, `crates/node/src/feeds/venue/standing.rs`). For each logged quote this reads, from each
vantage point's recording (`fetch/record_venues.py`), the source's top of book as of the same venue time: the newest
book the venue stamped at or before it, on either of Coinbase's hosts for `coinbase` (the node keeps the later
stamped of a source's quotes), and records the quote's distance from that book's mid in bps. An observer whose
newest book is more than `STALE_MS` older than the quote had no view of it, and is counted apart.

It also recomputes each logged index, the engine's rule over the quotes the log holds at each command's stamp (the
median of the sources stamped within `max_age_ms`, two sources averaged), against the same rule over the observer's
books at that stamp, which carries the gap between the node's clock and the venues' too.

Usage: python -I derive/quotes.py <node log dir> <out dir> <vantage name>=<recording dir> [...]

Writes `<out>/quotes.npz`: for every (vantage point, market, source) a histogram of the absolute distance in bps
(`BINS`), the count of exact matches, of quotes stamped on a book change and of quotes the observer had no view of,
each by hour; and the same for the index.
"""

import gzip
import json
import sys
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

import numpy as np

MARKETS = {1: "BTC", 2: "ETH", 3: "SOL"}
FEEDS = {"coinbase": ("coinbase", "coinbase_exchange"), "kraken": ("kraken",)}
STALE_MS = 5_000
MAX_AGE_MS = 1_000
# Distance bins in bps: 0.01 bps wide to 100 bps, one overflow bin.
BINS = np.concatenate([np.arange(0, 100.0001, 0.01), [np.inf]])


def node_quotes(log_dir: Path):
    """Every logged quote of the crypto markets as (command ms, market, source, quote ms, mid), in log order."""
    out = []
    manifest = log_dir / "manifest.jsonl"
    segments = sorted(p for p in log_dir.glob("*.jsonl") if p != manifest)
    for segment in segments:
        with segment.open() as fh:
            for line in fh:
                if '"type":"prices"' not in line:
                    continue
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue  # the segment the node is writing ends mid-line
                cmd = entry.get("cmd", {})
                market = cmd.get("market")
                if market not in MARKETS:
                    continue
                for q in cmd["quotes"]:
                    out.append((entry["ts"], market, q["source"], q["ts"], float(q["mid"])))
    return out


def recording(directory: Path, hours: set[str]):
    """Each feed's books in the given hours (by file), as {(feed, symbol): (venue ms array, mid array)}, sorted by
    venue time, the order the venue stamped them kept for equal stamps."""
    rows = defaultdict(list)
    for feed in ("coinbase", "coinbase_exchange", "kraken"):
        for hour in sorted(hours):
            path = directory / f"{feed}-{hour}.txt.gz"
            if not path.exists():
                continue
            try:
                with gzip.open(path, "rt") as fh:
                    for line in fh:
                        if line[0] != "B":
                            continue
                        parts = line.split()
                        if len(parts) != 6:
                            continue
                        bid, ask = float(parts[4]), float(parts[5])
                        rows[(feed, parts[1])].append((int(parts[3]), (bid + ask) / 2))
            except (EOFError, OSError):
                continue  # an hour whose recorder stopped before closing its file
    out = {}
    for key, values in rows.items():
        arr = np.array(values)
        order = np.argsort(arr[:, 0], kind="stable")
        out[key] = (arr[order, 0].astype(np.int64), arr[order, 1])
    return out


def view(books, source: str, symbol: str, ts: int):
    """The observer's newest book of `source` stamped at or before `ts`: (mid, its age in ms), or None."""
    best = None
    for feed in FEEDS[source]:
        if (feed, symbol) not in books:
            continue
        stamps, mids = books[(feed, symbol)]
        i = int(np.searchsorted(stamps, ts, side="right")) - 1
        if i < 0:
            continue
        if best is None or stamps[i] > best[2]:
            best = (mids[i], ts - int(stamps[i]), int(stamps[i]))
    return None if best is None else best[:2]


def hour_of(ms: int) -> str:
    return datetime.fromtimestamp(ms / 1000, tz=timezone.utc).strftime("%Y%m%d%H")


def hour_before(hour: str) -> str:
    return (datetime.strptime(hour, "%Y%m%d%H") - timedelta(hours=1)).strftime("%Y%m%d%H")


def compare(quotes, vantages: dict[str, Path]):
    hist = defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64))
    counts = defaultdict(lambda: np.zeros(4, dtype=np.int64))  # quotes, exact, stale, signed sum (x1e4)
    by_hour = defaultdict(list)
    for q in quotes:
        by_hour[hour_of(q[3])].append(q)
    for hour in sorted(by_hour):
        previous = hour_before(hour)
        for vantage, directory in vantages.items():
            books = recording(directory, {hour, previous})
            if not books:
                continue
            stored = {}
            for cmd_ms, market, source, ts, mid in by_hour[hour]:
                symbol = MARKETS[market]
                seen = view(books, source, symbol, ts)
                key = (vantage, symbol, source, hour)
                counts[key][0] += 1
                if seen is None or seen[1] > STALE_MS:
                    counts[key][2] += 1
                    continue
                distance = (mid - seen[0]) / seen[0] * 1e4
                counts[key][1] += distance == 0
                counts[key][3] += int(round(distance * 1e4))
                hist[key][np.searchsorted(BINS, abs(distance), side="right") - 1] += 1
                # The index the log holds at this command's stamp, against the observer's at the same stamp.
                stored[(market, source)] = (min(ts, cmd_ms), mid)
                logged = [m for (mk, _), (t, m) in stored.items() if mk == market and 0 <= cmd_ms - t <= MAX_AGE_MS]
                observed = [view(books, s, symbol, cmd_ms) for s in FEEDS]
                observed = [o[0] for o in observed if o is not None and o[1] <= MAX_AGE_MS]
                if len(logged) >= 2 and len(observed) >= 2:
                    index_distance = (float(np.median(logged)) - float(np.median(observed))) / float(np.median(observed)) * 1e4
                    ikey = (vantage, symbol, "index", hour)
                    counts[ikey][0] += 1
                    hist[ikey][np.searchsorted(BINS, abs(index_distance), side="right") - 1] += 1
    return hist, counts


def main(log_dir: Path, out: Path, vantages: dict[str, Path]):
    quotes = node_quotes(log_dir)
    hist, counts = compare(quotes, vantages)
    keys = sorted(hist)
    out.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(
        out / "quotes.npz",
        keys=np.array(["|".join(k) for k in keys]),
        hist=np.array([hist[k] for k in keys]),
        counts=np.array([counts[k] for k in keys]),
        bins=BINS,
    )
    print(json.dumps({"quotes": len(quotes), "keys": len(keys)}))


if __name__ == "__main__":
    pairs = dict(arg.split("=", 1) for arg in sys.argv[3:])
    main(Path(sys.argv[1]), Path(sys.argv[2]), {k: Path(v) for k, v in pairs.items()})

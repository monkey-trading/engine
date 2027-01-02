"""Measures how far each vantage point's view of a venue sits from the quotes that a node logged at the same times.

A vantage point is a machine that recorded a venue's order books (`fetch/record_venues.py`). The node's log records each
venue quote that the node accepted, in a `Prices` command. Each quote has a market, a source, a mid and an effective
time. The effective time is the venue's own timestamp. For a quiet book it is the venue's clock at an answered ping
(`crates/core/src/price.rs`, `crates/node/src/feeds/venue/standing.rs`).

The distances that this script measures are honest, because the node logged what the venues sent. The tolerance of a
price-vote rule must exceed the largest honest distance, or an honest quote fails a vote (`model/tolerance.py`).

For each logged quote, the script reads the source's top of book from each vantage point's recording, as of the quote's
effective time. That book is the newest one that the venue timestamped at or before that time. A change below the top of
the book counts as the same book with a fresh timestamp. For the `coinbase` source the script reads both of Coinbase's
hosts and uses the book with the later timestamp, because the node stores the later-timestamped of a source's quotes.
The script records the distance from the quote to that book's mid, in basis points. A vantage point whose newest book is
more than `STALE_MS` older than the quote had no view of the quote. The script counts those quotes apart.

The script also recomputes each logged index. It applies the engine's rule to the quotes that the log holds at each
command's timestamp (`logged_indices`). It compares that index with the same rule applied to the vantage point's books
at that timestamp. This comparison also carries the gap between the node's clock and the venues' clocks.

Usage: python -I derive/quotes.py <node log dir> <out dir> [--until YYYYmmddHH] <vantage name>=<recording dir> [...]

`--until` leaves out every command timestamped in that hour or later, because the recording ends there. The script reads
the log once, an hour of its commands at a time, so a week of quotes is never in memory together.

Writes `<out>/quotes.npz`. For every vantage point, market, source and hour of the quote's effective time, it holds a
histogram of the absolute distance in basis points (`BINS`) and four counts. The counts are quotes, exact matches,
quotes that the vantage point had no view of, and the sum of the signed distance in units of 1e-4 basis points. It holds
the same for the index, but only the count of compared quotes and the histogram are filled for the index.

The script does not record or fetch the books. `fetch/record_venues.py` records them. It does not extract the log's
segments, which `fetch/extract_segments.py` does. It does not summarise the histograms. `model/tolerance.py` does that.
"""

import gzip
import json
import math
import sys
import zlib
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

import numpy as np

MARKETS = {1: "BTC", 2: "ETH", 3: "SOL"}
FEEDS = {"coinbase": ("coinbase", "coinbase_exchange"), "kraken": ("kraken",)}
STALE_MS = 5_000
# A recording line's venue timestamp must fall between these limits, September 2020 and May 2033. A line outside them
# is garbled, and the script skips it.
PLAUSIBLE_MS = (1_600_000_000_000, 2_000_000_000_000)
# The maximum age of a quote, in milliseconds, in production's price rule for every crypto market
# (`config/production-genesis.toml`).
MAX_AGE_MS = 1_000
# The maximum divergence between sources, in basis points, in the same price rule.
MAX_DIVERGENCE_BPS = 25
# The distance histogram's bins, in basis points. Each bin is 0.01 basis points wide, up to 100 basis points. One last
# bin holds every larger distance.
BINS = np.concatenate([np.arange(0, 100.0001, 0.01), [np.inf]])


def first_stamp(segment: Path) -> int | None:
    """Returns the first command timestamp in a segment.

    Returns None when no line contains `"ts":`. Also returns None when the first line that contains it does not parse as
    JSON with a `ts` field.

    `fetch/extract_segments.py` names each extract by this timestamp.
    """
    with segment.open() as fh:
        for line in fh:
            if '"ts":' in line:
                try:
                    return json.loads(line)["ts"]
                except (json.JSONDecodeError, KeyError):
                    return None
    return None


def node_quotes(log_dir: Path, until_ms: int | None = None):
    """Yields every logged quote of the crypto markets in log order, one at a time, as (command ms, market, source,
    quote ms, mid).

    The quotes come from two places. First come the extracts of finished segments, `<node>/quotes/*.tsv.gz`, which the
    recording stores in place of the segments. Each extract is named by its segment's first timestamp. Then come the
    segments still in `log_dir`. The function leaves out commands timestamped at or after `until_ms`.

    The function lists the segments before it reads the extracts, and the extractor writes an extract before it removes
    its segment. A segment that is extracted while this function reads is therefore read from its extract, and only
    once.
    """
    manifest = log_dir / "manifest.jsonl"
    listed = []
    for p in sorted(log_dir.glob("*.jsonl")):
        if p == manifest:
            continue
        try:
            listed.append((p, f"{first_stamp(p)}-{p.stem}"))
        except FileNotFoundError:
            # The segment was extracted and removed after it was listed.
            # Its quotes are read from its extract, unless that extract was already read.
            listed.append((p, None))
    extracted = log_dir.parent.parent / "quotes"
    done = set()
    until = until_ms if until_ms is not None else math.inf

    def read_extract(path: Path):
        done.add(path.name.removesuffix(".tsv.gz"))
        with gzip.open(path, "rt") as fh:
            for line in fh:
                cmd_ms, market, source, ts, mid = line.split("\t")
                if int(market) in MARKETS and int(cmd_ms) < until:
                    yield int(cmd_ms), int(market), source, int(ts), float(mid)

    for path in sorted(extracted.glob("*.tsv.gz")) if extracted.is_dir() else []:
        yield from read_extract(path)
    for segment, name in listed:
        if name in done:
            continue
        try:
            fh = segment.open()
        except FileNotFoundError:
            late = sorted(extracted.glob(f"*-{segment.stem}.tsv.gz"))
            for path in late:
                if path.name.removesuffix(".tsv.gz") not in done:
                    yield from read_extract(path)
            continue
        with fh:
            for line in fh:
                if '"type":"prices"' not in line:
                    continue
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue  # The segment that the node is still writing can end in the middle of a line.
                cmd = entry.get("cmd", {})
                market = cmd.get("market")
                if market not in MARKETS or entry["ts"] >= until:
                    continue
                for q in cmd["quotes"]:
                    yield entry["ts"], market, q["source"], q["ts"], float(q["mid"])


class LoggedIndex:
    """Computes the index that the log holds at each quote's command timestamp, in the way the engine computes it.

    The log's quotes are fed in order. The class stores one quote for each market and source, with the timestamp
    `min(ts, cmd_ms)`. That is the quote's timestamp capped at the command's timestamp (`crates/core/src/marks.rs`). A
    new quote replaces the stored one in three cases. The first case is that no quote is stored for the source. The
    second is that the new capped timestamp is at or after the stored timestamp. The third is that the stored timestamp
    is later than the command's timestamp.

    The index is the median of the stored mids whose timestamps are within `MAX_AGE_MS` of the command
    (`crates/core/src/price.rs`). The index is NaN in two cases. The first is that fewer than two such mids exist. The
    second is that their spread is more than `MAX_DIVERGENCE_BPS` of the median, as `index_of` computes it.
    """

    def __init__(self):
        self.held = defaultdict(dict)  # Maps a market, then a source, to the stored (timestamp, mid).

    def __call__(self, cmd_ms: int, market: int, source: str, ts: int, mid: float) -> float:
        held = self.held[market]
        stamp = min(ts, cmd_ms)
        old = held.get(source)
        if old is None or stamp >= old[0] or old[0] > cmd_ms:
            held[source] = (stamp, mid)
        return index_of([m for s, m in held.values() if s <= cmd_ms and cmd_ms - s <= MAX_AGE_MS])


def logged_indices(quotes) -> list[float]:
    """Returns the `LoggedIndex` value at each quote of a list of quotes in log order."""
    index = LoggedIndex()
    return [index(*q) for q in quotes]


def index_of(mids) -> float:
    """Returns the engine's index over fresh mids (`crates/core/src/price.rs`), which is their median.

    Returns NaN with fewer than two mids. Also returns NaN when the spread between the largest and the smallest mid is
    more than `MAX_DIVERGENCE_BPS` of the median. The spread is truncated to whole basis points, as the engine truncates
    it.
    """
    if len(mids) < 2:
        return float("nan")
    ordered = sorted(mids)
    half = len(ordered) // 2
    mid = ordered[half] if len(ordered) % 2 else (ordered[half - 1] + ordered[half]) / 2
    return mid if int((ordered[-1] - ordered[0]) / mid * 1e4) <= MAX_DIVERGENCE_BPS else float("nan")


def by_command_hour(quotes):
    """Yields the log's quotes, in order, grouped by the hour of their command timestamps.

    Each item is the hour's start in milliseconds and the list of the hour's quotes.
    """
    hour, rows = None, []
    for q in quotes:
        start = q[0] - q[0] % 3_600_000
        if start != hour and rows:
            yield hour, rows
            rows = []
        hour = start
        rows.append(q)
    if rows:
        yield hour, rows


def stream(log_dir: Path, until_ms: int | None, process, in_order=None):
    """Calls `process(quotes, indices)` with batches of logged quotes and the logged index at each quote's command
    timestamp, and returns the number of quotes read.

    The quotes are grouped by the hour of the quote's own timestamp. An hour is fed once the log has reached a command
    in a later hour. A quote timestamped in one hour can be logged in the first commands of the next hour, and it is fed
    with its own hour. A quote timestamped in an hour that was already fed can only be older than an hour. It is fed
    with the next batch, and `process` adds it to its totals. Whatever is left when the log ends is fed at the end.

    When `in_order` is given, it is called as `in_order(quotes, indices)` with each hour of commands in log order.
    """
    index = LoggedIndex()
    pending = defaultdict(list)
    read = 0
    for start, rows in by_command_hour(node_quotes(log_dir, until_ms)):
        indices = [index(*q) for q in rows]
        if in_order is not None:
            in_order(rows, indices)
        for q, i in zip(rows, indices):
            pending[q[3] - q[3] % 3_600_000].append((q, i))
        read += len(rows)
        done = [h for h in pending if h < start]
        if done:
            batch = [row for h in sorted(done) for row in pending.pop(h)]
            process([q for q, _ in batch], [i for _, i in batch])
    if pending:
        batch = [row for h in sorted(pending) for row in pending.pop(h)]
        process([q for q, _ in batch], [i for _, i in batch])
    return read


def until_of(args: list[str]) -> tuple[int | None, list[str]]:
    """Returns the value of `--until YYYYmmddHH` in the arguments, as milliseconds since the epoch in UTC, and the
    arguments left.

    Returns None for the value when the option is absent.
    """
    if "--until" not in args:
        return None, args
    i = args.index("--until")
    hour = datetime.strptime(args[i + 1], "%Y%m%d%H").replace(tzinfo=timezone.utc)
    return int(hour.timestamp() * 1000), args[:i] + args[i + 2:]


def gzip_lines(path: Path):
    """Yields the lines of a recording's hourly file, one gzip member at a time.

    A recorder that stops in the middle of an hour leaves a member with no trailer, and its restart appends a new
    member. The function inflates each member in chunks. For a truncated member it yields the whole lines before the
    fault and drops a partial last line. It then reads the next member from its own header.
    """
    data = path.read_bytes()
    start = 0
    while start < len(data):
        inflate = zlib.decompressobj(16 + zlib.MAX_WBITS)
        out, pos = [], start
        while pos < len(data) and not inflate.eof:
            chunk = data[pos : pos + 4096]
            saved = inflate.copy()
            try:
                out.append(inflate.decompress(chunk))
            except zlib.error:
                # Feed the faulty chunk a byte at a time, so that everything that inflates before the fault is kept.
                inflate = saved
                for i in range(len(chunk)):
                    try:
                        out.append(inflate.decompress(chunk[i : i + 1]))
                    except zlib.error:
                        break
                break
            pos += len(chunk)
        text = b"".join(out)
        if inflate.eof:
            start = pos - len(inflate.unused_data)
        else:
            text = text[: text.rfind(b"\n") + 1]
            following = data.find(b"\x1f\x8b\x08", start + 10)
            start = following if following > 0 else len(data)
        yield from text.decode(errors="replace").splitlines()


def recording(directory: Path, hours: set[str]):
    """Returns each feed's books in the given hours, as {(feed, symbol): (venue ms array, mid array)}.

    The arrays are sorted by venue timestamp. Lines with equal timestamps stay in the order of the file.

    A `B` line is a change of the top of the book, and a `K` line is a change below an unchanged top
    (`fetch/record_venues.py`). A `K` line repeats the mid of the book before it, at the new timestamp. A `K` line
    before any `B` line has no mid, and the function drops it. An hour with no file for a feed gives no lines for that
    feed.
    """
    rows = defaultdict(list)
    for feed in ("coinbase", "coinbase_exchange", "kraken"):
        for hour in sorted(hours):
            path = directory / f"{feed}-{hour}.txt.gz"
            if not path.exists():
                continue
            for line in gzip_lines(path):
                parts = line.split()
                try:
                    stamp = int(parts[3])
                    if not PLAUSIBLE_MS[0] < stamp < PLAUSIBLE_MS[1]:
                        continue
                    if parts[0] == "B" and len(parts) == 6:
                        bid, ask = float(parts[4]), float(parts[5])
                        if not 0 < bid < ask:
                            continue
                        rows[(feed, parts[1])].append((stamp, (bid + ask) / 2))
                    elif parts[0] == "K" and len(parts) == 4:
                        # The book changed below its top. The mid is as it was, and the book is fresh at this timestamp.
                        rows[(feed, parts[1])].append((stamp, float("nan")))
                except (ValueError, IndexError):
                    continue  # A recovered gzip member can leave a garbled line.
    out = {}
    for key, values in rows.items():
        arr = np.array(values)
        order = np.argsort(arr[:, 0], kind="stable")
        stamps, mids = arr[order, 0].astype(np.int64), arr[order, 1]
        # A freshness line takes the mid of the latest line with a mid before it, in sorted order.
        valid = ~np.isnan(mids)
        if not valid.any():
            continue
        last = np.maximum.accumulate(np.where(valid, np.arange(len(mids)), -1))
        keep = last >= 0
        out[key] = (stamps[keep], mids[last[keep]])
    return out


def view(books, source: str, symbol: str, ts: int):
    """Returns the mid and the age in milliseconds of the vantage point's newest book of `source`.

    The book is the newest one timestamped at or before `ts`.

    Returns None when there is no such book. When the source has two feeds, the book with the later timestamp is used.
    """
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


def views(books, source: str, symbol: str, ts: np.ndarray):
    """Returns `view` for many timestamps at once, as two arrays.

    The arrays hold each timestamp's newest book mid of `source`, and its age. Where the vantage point has no such
    book, the mid is NaN and the age is infinite.
    """
    mid = np.full(len(ts), np.nan)
    stamp = np.full(len(ts), np.iinfo(np.int64).min, dtype=np.int64)
    for feed in FEEDS[source]:
        if (feed, symbol) not in books:
            continue
        stamps, mids = books[(feed, symbol)]
        i = np.searchsorted(stamps, ts, side="right") - 1
        ok = i >= 0
        newer = ok & (stamps[np.maximum(i, 0)] > stamp)
        stamp = np.where(newer, stamps[np.maximum(i, 0)], stamp)
        mid = np.where(newer, mids[np.maximum(i, 0)], mid)
    age = np.where(np.isnan(mid), np.inf, (ts - stamp).astype(float))
    return mid, age


def recorded_span(directory: Path) -> tuple[str, str] | None:
    """Returns the first and last hour, as `YYYYmmddHH` strings, in which a vantage point recorded any book feed.

    The hours are read from the names of its files. Returns None when it recorded none.
    """
    hours = sorted(p.name.split("-")[-1].split(".")[0] for feed in ("coinbase", "coinbase_exchange", "kraken")
                   for p in directory.glob(f"{feed}-*.txt.gz"))
    return (hours[0], hours[-1]) if hours else None


def totals():
    """Returns the running totals, as two dicts that are each keyed by vantage point, market, source and
    hour.

    The first dict holds a histogram of absolute distances. The second holds an array of four counts. The counts are
    quotes, exact matches, quotes with no view, and the signed distance sum in units of 1e-4 basis points. For the
    index, the source in the key is `index`.
    """
    return (defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),
            defaultdict(lambda: np.zeros(4, dtype=np.int64)))


def compare(quotes, vantages: dict[str, Path], indices=None, into=None):
    """Adds `quotes` to the totals `into` and returns them.

    `into` is a new set of totals when it is not given. `indices` holds the logged index at each quote's command. It is
    computed with `logged_indices` when it is not given.
    """
    hist, counts = into if into is not None else totals()
    if indices is None:
        indices = logged_indices(quotes)
    groups = defaultdict(list)
    for (cmd_ms, market, source, ts, mid), index in zip(quotes, indices):
        groups[(hour_of(ts), MARKETS[market], source)].append((cmd_ms, ts, mid, index))
    hours = sorted({h for h, _, _ in groups})
    spans = {vantage: recorded_span(directory) for vantage, directory in vantages.items()}
    for hour in hours:
        for vantage, directory in vantages.items():
            # An hour outside the vantage point's recorded span is skipped, and its quotes are not counted. Inside the
            # span, an hour with no book is an outage, and its quotes count as having no view.
            span = spans[vantage]
            if span is None or not span[0] <= hour <= span[1]:
                continue
            books = recording(directory, {hour, hour_before(hour)})
            for (h, symbol, source), rows in groups.items():
                if h != hour:
                    continue
                arr = np.array(rows)
                cmd_ms, ts, mid, logged = arr[:, 0].astype(np.int64), arr[:, 1].astype(np.int64), arr[:, 2], arr[:, 3]
                seen, age = views(books, source, symbol, ts)
                fresh = age <= STALE_MS
                distance = (mid[fresh] - seen[fresh]) / seen[fresh] * 1e4
                key = (vantage, symbol, source, hour)
                counts[key] += (len(ts), int((distance == 0).sum()), int((~fresh).sum()),
                                int(np.round(distance * 1e4).sum()))
                hist[key] += np.histogram(np.abs(distance), BINS)[0]
                # Compare the logged index at each command's timestamp with the vantage point's index at the same
                # timestamp. The vantage point's index is the mean of its two sources' mids. The comparison counts a
                # quote only when all three conditions hold. The logged index must exist, both views must be at most
                # `MAX_AGE_MS` old, and the views' spread must be within `MAX_DIVERGENCE_BPS` in whole basis points.
                observed = [views(books, s, symbol, cmd_ms) for s in FEEDS]
                both = np.all([a <= MAX_AGE_MS for _, a in observed], axis=0) & ~np.isnan(logged)
                mids = np.array([m for m, _ in observed])
                spread = np.abs(mids[0] - mids[1]) / np.mean(mids, axis=0) * 1e4
                both &= np.trunc(np.nan_to_num(spread, nan=np.inf)) <= MAX_DIVERGENCE_BPS
                if both.any():
                    reference = np.mean([m[both] for m, _ in observed], axis=0)
                    ikey = (vantage, symbol, "index", hour)
                    counts[ikey][0] += int(both.sum())
                    hist[ikey] += np.histogram(np.abs(logged[both] - reference) / reference * 1e4, BINS)[0]
    return hist, counts


def main(log_dir: Path, out: Path, vantages: dict[str, Path], until_ms: int | None = None):
    hist, counts = totals()
    read = stream(log_dir, until_ms, lambda quotes, indices: compare(quotes, vantages, indices, (hist, counts)))
    keys = sorted(hist)
    out.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(
        out / "quotes.npz",
        keys=np.array(["|".join(k) for k in keys]),
        hist=np.array([hist[k] for k in keys]),
        counts=np.array([counts[k] for k in keys]),
        bins=BINS,
    )
    print(json.dumps({"quotes": read, "keys": len(keys)}))


if __name__ == "__main__":
    until, args = until_of(sys.argv[1:])
    pairs = dict(arg.split("=", 1) for arg in args[2:])
    main(Path(args[0]), Path(args[1]), {k: Path(v) for k, v in pairs.items()}, until)

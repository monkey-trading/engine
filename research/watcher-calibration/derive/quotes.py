"""How far each vantage point's view of a venue sits from the quotes a node logged at the same stamps.

The node's log carries each venue quote it took as a `Prices` command: the market, the source, the mid and the
quote's effective time, the venue's own stamp or, for a quiet book, the venue's clock at an answered ping
(`crates/core/src/price.rs`, `crates/node/src/feeds/venue/standing.rs`). For each logged quote this reads, from each
vantage point's recording (`fetch/record_venues.py`), the source's top of book as of the same venue time: the newest
book the venue stamped at or before it, a change below the top counting as the same book freshly stamped, on either of Coinbase's hosts for `coinbase` (the node keeps the later
stamped of a source's quotes), and records the quote's distance from that book's mid in bps. An observer whose
newest book is more than `STALE_MS` older than the quote had no view of it, and is counted apart.

It also recomputes each logged index, the engine's rule over the quotes the log holds at each command's stamp
(`logged_indices`), against the same rule over the observer's books at that stamp, which carries the gap between the
node's clock and the venues' too.

Usage: python -I derive/quotes.py <node log dir> <out dir> [--until YYYYmmddHH] <vantage name>=<recording dir> [...]

`--until` leaves out every command from that hour on, the recording's end. The log is read once, an hour of its
commands at a time, so a week of quotes never sits in memory together.

Writes `<out>/quotes.npz`: for every (vantage point, market, source) and hour a histogram of the absolute distance
in bps (`BINS`) and four counts, of quotes, of exact matches, of quotes the observer had no view of and the sum of the
signed distance in units of 1e-4 bps; and the same for the index.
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
# Venue stamps a recording line may carry, from 2020 to 2033: anything else is a garbled line.
PLAUSIBLE_MS = (1_600_000_000_000, 2_000_000_000_000)
MAX_AGE_MS = 1_000
# The production price rule of every crypto market (`config/production-genesis.toml`).
MAX_DIVERGENCE_BPS = 25
# Distance bins in bps: 0.01 bps wide to 100 bps, one overflow bin.
BINS = np.concatenate([np.arange(0, 100.0001, 0.01), [np.inf]])


def first_stamp(segment: Path) -> int | None:
    """A segment's first command stamp, which `fetch/extract_segments.py` names its extract by."""
    with segment.open() as fh:
        for line in fh:
            if '"ts":' in line:
                try:
                    return json.loads(line)["ts"]
                except (json.JSONDecodeError, KeyError):
                    return None
    return None


def node_quotes(log_dir: Path, until_ms: int | None = None):
    """Every logged quote of the crypto markets as (command ms, market, source, quote ms, mid), in log order: the
    quotes extracted from finished segments (`<node>/quotes/*.tsv.gz`, named by each segment's first stamp, which the
    recording keeps in place of the segments), then each segment still in `log_dir`. The segments are listed before
    the extracts, and the extractor writes an extract before it removes its segment, so a segment extracted while
    this reads is read from its extract, once. Yields them one at a time, leaving out commands stamped at or after
    `until_ms`."""
    manifest = log_dir / "manifest.jsonl"
    listed = []
    for p in sorted(log_dir.glob("*.jsonl")):
        if p == manifest:
            continue
        try:
            listed.append((p, f"{first_stamp(p)}-{p.stem}"))
        except FileNotFoundError:
            listed.append((p, None))  # extracted and removed since it was listed: its extract is read below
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
                    continue  # the segment the node is writing ends mid-line
                cmd = entry.get("cmd", {})
                market = cmd.get("market")
                if market not in MARKETS or entry["ts"] >= until:
                    continue
                for q in cmd["quotes"]:
                    yield entry["ts"], market, q["source"], q["ts"], float(q["mid"])


class LoggedIndex:
    """The index the log holds at each quote's command stamp, as the engine computes it, fed the log's quotes in
    order: each source's stored quote replaced only by one stamped at or after it, or when the stored one is stamped
    past the sequenced time (`crates/core/src/marks.rs`), a quote stamped ahead stored at the sequenced time, and the
    median of the sources stamped within `MAX_AGE_MS` (`crates/core/src/price.rs`); NaN with fewer than two."""

    def __init__(self):
        self.held = defaultdict(dict)  # market -> source -> (stamp, mid)

    def __call__(self, cmd_ms: int, market: int, source: str, ts: int, mid: float) -> float:
        held = self.held[market]
        stamp = min(ts, cmd_ms)
        old = held.get(source)
        if old is None or stamp >= old[0] or old[0] > cmd_ms:
            held[source] = (stamp, mid)
        return index_of([m for s, m in held.values() if s <= cmd_ms and cmd_ms - s <= MAX_AGE_MS])


def logged_indices(quotes) -> list[float]:
    """`LoggedIndex` over a list of quotes in log order."""
    index = LoggedIndex()
    return [index(*q) for q in quotes]


def index_of(mids) -> float:
    """The engine's index over fresh mids (`crates/core/src/price.rs`): their median, or NaN with fewer than two or
    with their spread past `MAX_DIVERGENCE_BPS` of it, in whole bps, as the engine truncates it."""
    if len(mids) < 2:
        return float("nan")
    ordered = sorted(mids)
    half = len(ordered) // 2
    mid = ordered[half] if len(ordered) % 2 else (ordered[half - 1] + ordered[half]) / 2
    return mid if int((ordered[-1] - ordered[0]) / mid * 1e4) <= MAX_DIVERGENCE_BPS else float("nan")


def by_command_hour(quotes):
    """The log's quotes, in order, an hour of command stamps at a time: (the hour's start in ms, its quotes)."""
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
    """Feeds `process(quotes, indices)` every logged quote and the logged index at its command, grouped by the hour
    of the quote's own stamp, each hour once the log has passed into the hour after it, so an hour's quotes logged
    in the next hour's first commands go with it. A quote stamped in an hour already fed, which only a quote older
    than an hour could be, is fed with the next batch: `process` adds to its totals. `in_order(quotes, indices)`,
    if given, is fed each hour of commands in log order. Returns the quotes read."""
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
    """`--until YYYYmmddHH` from the arguments, as ms, and the arguments left."""
    if "--until" not in args:
        return None, args
    i = args.index("--until")
    hour = datetime.strptime(args[i + 1], "%Y%m%d%H").replace(tzinfo=timezone.utc)
    return int(hour.timestamp() * 1000), args[:i] + args[i + 2:]


def gzip_lines(path: Path):
    """The lines of a recording's hour file, member by member: a recorder stopped mid-hour leaves a member with no
    trailer, and its restart appends a new one, so each member is inflated in chunks and a truncated one gives its
    whole lines before the fault, the next member read from its own header on."""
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
                # Feed the faulty chunk a byte at a time, keeping what inflates before the fault.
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
    """Each feed's books in the given hours (by file), as {(feed, symbol): (venue ms array, mid array)}, sorted by
    venue time, the order the venue stamped them kept for equal stamps."""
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
                        # The book changed below its top: the same mid, fresh at this stamp.
                        rows[(feed, parts[1])].append((stamp, float("nan")))
                except (ValueError, IndexError):
                    continue  # a line a recovered member garbled
    out = {}
    for key, values in rows.items():
        arr = np.array(values)
        order = np.argsort(arr[:, 0], kind="stable")
        stamps, mids = arr[order, 0].astype(np.int64), arr[order, 1]
        # A freshness line carries the mid of the book before it.
        valid = ~np.isnan(mids)
        if not valid.any():
            continue
        last = np.maximum.accumulate(np.where(valid, np.arange(len(mids)), -1))
        keep = last >= 0
        out[key] = (stamps[keep], mids[last[keep]])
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


def views(books, source: str, symbol: str, ts: np.ndarray):
    """`view` for many stamps at once: each stamp's newest book mid of `source` and its age, NaN and infinite where the
    observer holds none."""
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
    """The first and last hour a vantage point recorded any book feed, from its files' names."""
    hours = sorted(p.name.split("-")[-1].split(".")[0] for feed in ("coinbase", "coinbase_exchange", "kraken")
                   for p in directory.glob(f"{feed}-*.txt.gz"))
    return (hours[0], hours[-1]) if hours else None


def totals():
    """The observers' running totals: a distance histogram and four counts (quotes, exact, no view, signed sum x1e4)
    for each key."""
    return (defaultdict(lambda: np.zeros(len(BINS) - 1, dtype=np.int64)),
            defaultdict(lambda: np.zeros(4, dtype=np.int64)))


def compare(quotes, vantages: dict[str, Path], indices=None, into=None):
    """Adds `quotes`, with the logged index at each one's command (`logged_indices` of them unless given), to the
    totals `into` (new ones unless given), and returns them."""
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
            # An hour inside the vantage point's recording with no book is an outage: its quotes count as no view.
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
                # The index the log holds at each command's stamp, against the observer's at the same stamp.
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

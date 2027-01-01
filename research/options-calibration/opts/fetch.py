"""This module pulls raw data from the options venue's public API and from two spot venues' public endpoints.

The pulls go into the gitignored directory `data/raw/`. They are the volatility index, option trades, one-minute and
hourly candles, and order books.

Every call is a plain GET with no key. Calls are paced at `PACE_S` and retried with a growing delay. Each stage
writes each file once and skips a file that is already on disk, so a stopped pull resumes. The depth stage is the
exception, because it writes a new snapshot on each round.

This module does not read the files that it writes. Other modules, such as `opts.io` and `opts.window`, read them.
`fetch.py` in the study's directory is the command line that calls these stages.
"""

import csv
import gzip
import json
import time
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone

from opts.common import CURRENCIES, DAY_MS, HISTORY, HISTORY_START, HOUR_MS, LIVE, PACE_S, RAW, ms

UA = {"User-Agent": "options-calibration-research/1"}
_last = [0.0]


def get(url: str, params: dict):
    """Returns the parsed JSON of a GET of `url` with `params`, at most one call each `PACE_S` seconds.

    The function retries an `OSError` or a body that is not JSON, up to eight attempts in all. The wait before
    each retry is `2 ** attempt` seconds, at most 60. After the last attempt, it raises a `RuntimeError` that includes
    the URL. Each call times out after 60 seconds.
    """
    full = url + "?" + urllib.parse.urlencode(params)
    for attempt in range(8):
        wait = _last[0] + PACE_S - time.monotonic()
        if wait > 0:
            time.sleep(wait)
        _last[0] = time.monotonic()
        try:
            with urllib.request.urlopen(urllib.request.Request(full, headers=UA), timeout=60) as r:
                return json.load(r)
        except (OSError, json.JSONDecodeError) as e:
            if attempt == 7:
                raise RuntimeError(f"{full}: {e}") from e
            time.sleep(min(60, 2**attempt))
    raise AssertionError("unreachable")


def write_gz(path, header, rows):
    """Writes `header` and `rows` as a gzip-compressed CSV file at `path`, and creates the directory if needed.

    The function writes a temporary file first and then replaces `path`, so a stopped run never leaves a partial file
    at `path`.
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    with gzip.open(tmp, "wt", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(header)
        w.writerows(rows)
    tmp.replace(path)


def fetch_dvol(cur: str, resolution: int, start_ms: int, end_ms: int):
    """Returns the volatility index's rows, each `[ts_ms, open, high, low, close]`, for one currency and resolution.

    The rows are in the range from `start_ms` to `end_ms`, sorted by time. The function relies on a call returning
    at most 1,000 buckets, the newest of its range. A call that returns 1,000 buckets may have left older ones out,
    so the function then reads backwards from the oldest bucket that it received.
    """
    rows = {}
    while end_ms > start_ms:
        data = get(f"{LIVE}/get_volatility_index_data", {
            "currency": cur, "start_timestamp": start_ms, "end_timestamp": end_ms, "resolution": resolution})["result"]["data"]
        rows.update({row[0]: row for row in data})
        if len(data) < 1000:
            break
        end_ms = data[0][0] - 1
    return sorted(rows.values())


def stage_dvol(now_ms: int):
    """Pulls the volatility index of both currencies up to `now_ms`, unless its file is already on disk.

    The hourly file starts at `HISTORY_START` and is pulled in 30-day ranges. The one-minute file starts at
    21 May 2026.
    """
    for cur in CURRENCIES:
        hourly = RAW / "dvol" / f"{cur}_3600.csv.gz"
        if not hourly.exists():
            rows = []
            t = ms(HISTORY_START)
            while t < now_ms:
                rows += fetch_dvol(cur, 3600, t, min(now_ms, t + 30 * DAY_MS))
                t += 30 * DAY_MS
            write_gz(hourly, ["ts_ms", "open", "high", "low", "close"], sorted({r[0]: r for r in rows}.values()))
        minute = RAW / "dvol" / f"{cur}_60.csv.gz"
        if not minute.exists():
            start = ms(datetime(2026, 5, 21, tzinfo=timezone.utc))
            write_gz(minute, ["ts_ms", "open", "high", "low", "close"], fetch_dvol(cur, 60, start, now_ms))


def fetch_trades(cur: str, start_ms: int, end_ms: int, host: str = HISTORY):
    """Returns every option trade of a currency from `start_ms` up to but not including `end_ms`.

    Each trade is a tuple of its time in milliseconds, instrument name, implied volatility in volatility points,
    index price and size. The implied volatility is `None` when the venue gives none. The function reads pages of
    1,000 trades in time order, and it drops a trade whose identifier it has already seen.
    """
    seen, out, cursor = set(), [], start_ms
    while cursor < end_ms:
        r = get(f"{host}/get_last_trades_by_currency_and_time", {
            "currency": cur, "kind": "option", "start_timestamp": cursor, "end_timestamp": end_ms - 1,
            "count": 1000, "sorting": "asc"})["result"]
        fresh = 0
        for t in r["trades"]:
            if t["trade_id"] not in seen:
                seen.add(t["trade_id"])
                out.append((t["timestamp"], t["instrument_name"], t.get("iv"), t["index_price"], t["amount"]))
                fresh += 1
        if not r["has_more"] or not r["trades"]:
            break
        last = r["trades"][-1]["timestamp"]
        cursor = last if fresh else last + 1
    return out


def stage_trades(cur: str, first: datetime, last: datetime, windows_only: bool = False):
    """Pulls a currency's option trades for each day from `first` to `last`, unless the day's file is on disk.

    A day's file holds the trades from 12:00 to 14:00 UTC. Every seventh day, counted from `first`, it holds the whole
    day instead, unless `windows_only` is set.
    """
    day = first
    n = 0
    while day <= last:
        path = RAW / "trades" / cur / f"{day:%Y-%m-%d}.csv.gz"
        if not path.exists():
            full = n % 7 == 0 and not windows_only
            start = ms(day) + (0 if full else 12 * HOUR_MS)
            end = ms(day) + (DAY_MS if full else 14 * HOUR_MS)
            write_gz(path, ["ts_ms", "instrument", "iv", "index", "amount"], fetch_trades(cur, start, end))
        day += timedelta(days=1)
        n += 1


def stage_index(symbol: str, first: datetime, last: datetime):
    """Pulls Coinbase's one-minute candles for `symbol` between `first` and `last`.

    The stage writes one file a month and skips a month whose file is on disk.

    A Coinbase call returns at most 300 candles. Each row is `[ts_s, low, high, open, close]`, where `ts_s` is the
    candle's open time in seconds. The first and last months' files cover only the part of the month between `first`
    and `last`.
    """
    month = first.replace(day=1)
    while month < last:
        nxt = (month + timedelta(days=32)).replace(day=1)
        path = RAW / "index" / symbol / f"{month:%Y-%m}.csv.gz"
        if not path.exists():
            rows, t = {}, max(month, first)
            end = min(nxt, last)
            while t < end:
                t2 = min(end, t + timedelta(minutes=300))
                for c in get(f"https://api.exchange.coinbase.com/products/{symbol}/candles", {
                        "granularity": 60, "start": t.strftime("%Y-%m-%dT%H:%M:%SZ"),
                        "end": (t2 - timedelta(minutes=1)).strftime("%Y-%m-%dT%H:%M:%SZ")}):
                    rows[c[0]] = c[:5]
                t = t2
            write_gz(path, ["ts_s", "low", "high", "open", "close"], sorted(rows.values()))
        month = nxt


def stage_hours(symbol: str, first: datetime, last: datetime):
    """Pulls Coinbase's hourly candles for `symbol` from `first` up to but not including `last`.

    The stage skips the pull when the file is on disk.

    A Coinbase call returns at most 300 candles. The rows have the same fields as those of `stage_index`. The file
    holds the whole range.
    """
    path = RAW / "hours" / f"{symbol}.csv.gz"
    if path.exists():
        return
    rows, t = {}, first
    while t < last:
        t2 = min(last, t + timedelta(hours=300))
        for c in get(f"https://api.exchange.coinbase.com/products/{symbol}/candles", {
                "granularity": 3600, "start": t.strftime("%Y-%m-%dT%H:%M:%SZ"),
                "end": (t2 - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")}):
            rows[c[0]] = c[:5]
        t = t2
    write_gz(path, ["ts_s", "low", "high", "open", "close"], sorted(rows.values()))


# The first day that the `short` stage pulls.
SHORT_FIRST = datetime(2023, 1, 1, tzinfo=timezone.utc)


def stage_short(cur: str, first: datetime, last: datetime):
    """Pulls a currency's trades in the six hours before each day's 08:00 UTC expiry, from 02:00 to 08:00, for each day.

    These hours are the last ones of the daily series. The stage keeps only the trades whose expiry is the day's own
    or the next day's, which drops the long-dated trades that the other stages read. A day whose file is on disk is
    skipped.
    """
    from opts.smile import parse

    day = first
    while day <= last:
        path = RAW / "short" / cur / f"{day:%Y-%m-%d}.csv.gz"
        if not path.exists():
            rows = fetch_trades(cur, ms(day) + 2 * HOUR_MS, ms(day) + 8 * HOUR_MS)
            keep = [r for r in rows if (p := parse(r[1])) and p[0] <= ms(day) + 2 * DAY_MS]
            write_gz(path, ["ts_ms", "instrument", "iv", "index", "amount"], keep)
        day += timedelta(days=1)


BOOKS = {
    "coinbase": ("https://api.exchange.coinbase.com/products/{sym}/book", {"level": 3}),
    "kraken": ("https://api.kraken.com/0/public/Depth", {"count": 500}),
}
KRAKEN_PAIR = {"BTC-USD": "XBTUSD", "ETH-USD": "ETHUSD"}


def book_snapshot(venue: str, symbol: str):
    """Returns one public order book as `(bids, asks)`, each a list of `(price, size)`, best first."""
    url, params = BOOKS[venue]
    if venue == "coinbase":
        d = get(url.format(sym=symbol), params)
        side = lambda k: [(float(x[0]), float(x[1])) for x in d[k]]  # noqa: E731
        return side("bids"), side("asks")
    d = get(url, params | {"pair": KRAKEN_PAIR[symbol]})["result"]
    d = next(iter(d.values()))
    side = lambda k: [(float(x[0]), float(x[1])) for x in d[k]]  # noqa: E731
    return side("bids"), side("asks")


def stage_depth(snapshots: int, every_s: int):
    """Pulls `snapshots` rounds of the order books of both venues for both markets, `every_s` seconds apart.

    Each round writes a new file for each venue and market, named by the time of the round. The stage never skips a
    round, so a second run adds snapshots.
    """
    for i in range(snapshots):
        now = datetime.now(timezone.utc)
        for venue in BOOKS:
            for sym in ("BTC-USD", "ETH-USD"):
                path = RAW / "depth" / venue / sym / f"{now:%Y%m%dT%H%M%S}.csv.gz"
                bids, asks = book_snapshot(venue, sym)
                write_gz(path, ["side", "price", "size"], [("b", p, s) for p, s in bids] + [("a", p, s) for p, s in asks])
        if i + 1 < snapshots:
            time.sleep(every_s)

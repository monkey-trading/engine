"""Raw pulls from the venue's public API and Coinbase's public candles, into gitignored `data/raw/`.

Every call is a plain GET with no key, paced at `PACE_S`, retried with backoff, and written once:
a stage skips what is on disk, so a stopped pull resumes.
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
    """One paced GET returning the parsed JSON, retried on rate limits and transient faults."""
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
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    with gzip.open(tmp, "wt", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(header)
        w.writerows(rows)
    tmp.replace(path)


def fetch_dvol(cur: str, resolution: int, start_ms: int, end_ms: int):
    """The volatility index's open, high, low and close, one row a bucket.

    A call returns the newest 1,000 buckets of its range, so a longer range is read backwards from its end.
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
    """Every option trade of a currency in [start, end): time, instrument, IV in vol points, index, size."""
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


def stage_trades(cur: str, first: datetime, last: datetime):
    """Two hours of every day (12:00 to 14:00 UTC), and every seventh day in full."""
    day = first
    n = 0
    while day <= last:
        path = RAW / "trades" / cur / f"{day:%Y-%m-%d}.csv.gz"
        if not path.exists():
            full = n % 7 == 0
            start = ms(day) + (0 if full else 12 * HOUR_MS)
            end = ms(day) + (DAY_MS if full else 14 * HOUR_MS)
            write_gz(path, ["ts_ms", "instrument", "iv", "index", "amount"], fetch_trades(cur, start, end))
        day += timedelta(days=1)
        n += 1


def stage_index(symbol: str, first: datetime, last: datetime):
    """Coinbase one-minute candles (300 a call), one file a month: open time, low, high, open, close."""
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
    """Coinbase hourly candles (300 a call) for [first, last): open time, low, high, open, close."""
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

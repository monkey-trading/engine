"""Builds the daily bars of the 20 US shares as a grid, and flags the gap of each earnings release.

A share's gap is the open of a regular session against the close of the session before it. The gap is adjusted
for splits and dividends, so that a corporate action is not a market gap. The engine's corporate actions pay a
dividend as cash and re-base a split.

The grid has the same bar shape as the cap study's grid, with one step for each calendar day from `DAY0`.
`gstops.sim` therefore reads it in the same way as it reads the hourly bars. Each step holds four log returns in
millionths. They are the gap, and the high, low and close, each against the open. A day with no session holds `CLOSED`.

The gap of an earnings release is the gap of the first session that opens after EDGAR accepted the issuer's Form
8-K that carries Item 2.02. A session opens at 9:30 New York time. A release before 9:30 gaps into the session of
the same day, when that day is a session. A release at or after 9:30, including one during the session, gaps
into the next session's open. `derive` drops a release that has no session after it, and a release whose session
is 5 or more days after the release's UTC date.

The module does not download data. `fetch.py` does.
"""

import csv
import gzip
import json
from datetime import UTC, date, datetime, time, timedelta
from zoneinfo import ZoneInfo

import numpy as np

from gstops.common import DERIVED, RAW, SHARES, UNIT
from gstops.fetch import YAHOO_TICKER

NEW_YORK = ZoneInfo("America/New_York")
DAY0 = date(2016, 1, 1)  # The date of the grid's first step.
CLOSED = np.iinfo(np.int32).min  # The value of a bar on a day with no session.
OPEN_TIME = time(9, 30)  # The time of day, in New York, at which a regular session opens.


def adjust_split(gap: float, numerator: float, denominator: float) -> float:
    """Returns `gap` with the split's ratio taken off, when the bar before the split was not split-adjusted.

    Yahoo's daily bars are split-adjusted. A gap within 15% of `ln(denominator / numerator)` therefore shows that
    the bar before the split is raw, and the function subtracts that value. Any other gap is returned unchanged.
    """
    jump = np.log(denominator / numerator)
    return gap - jump if abs(gap - jump) < 0.15 * abs(jump) else gap


def session_day(ts: int) -> date:
    """Returns the New York date of the Unix timestamp `ts`, in seconds."""
    return datetime.fromtimestamp(ts, UTC).astimezone(NEW_YORK).date()


def load_yahoo(symbol: str) -> dict:
    """Returns the raw Yahoo daily bars of `symbol`, with its dividends and splits keyed by session day."""
    path = RAW / "yahoo" / f"{YAHOO_TICKER.get(symbol, symbol)}_1d.json.gz"
    result = json.loads(gzip.decompress(path.read_bytes()))["chart"]["result"][0]
    q = result["indicators"]["quote"][0]
    events = result.get("events", {})
    return {"days": [session_day(t) for t in result["timestamp"]],
            "open": q["open"], "high": q["high"], "low": q["low"], "close": q["close"],
            "dividends": {session_day(int(k)): v["amount"] for k, v in events.get("dividends", {}).items()},
            "splits": {session_day(int(k)): (v["numerator"], v["denominator"]) for k, v in events.get("splits", {}).items()}}


def bars(raw: dict) -> dict[date, tuple[int, int, int, int]]:
    """Returns the four log returns in millionths for each session day of `raw`.

    A session with a missing price, or a price that is not positive, is dropped. The first session kept has a gap
    of 0. Each later gap is measured from the close of the previous session kept, with the day's dividend added
    back to the open. On a split day, `adjust_split` also takes the split's ratio off the gap when the bar before the
    split is raw.
    """
    out, prev_close = {}, None
    for i, day in enumerate(raw["days"]):
        o, h, l, c = (raw[k][i] for k in ("open", "high", "low", "close"))
        if None in (o, h, l, c) or min(o, h, l, c) <= 0:
            continue
        if prev_close is None:
            gap = 0.0
        else:
            gap = float(np.log((o + raw["dividends"].get(day, 0.0)) / prev_close))
            if day in raw["splits"]:
                gap = adjust_split(gap, *raw["splits"][day])
        out[day] = tuple(int(round(v * UNIT)) for v in (gap, np.log(h / o), np.log(l / o), np.log(c / o)))
        prev_close = c
    return out


def dividend_fractions(raw: dict) -> dict[date, float]:
    """Returns each ex-dividend date's dividend as a share of the previous session's close.

    A dividend before the first valid close is left out.
    """
    out, prev = {}, None
    for i, day in enumerate(raw["days"]):
        if day in raw["dividends"] and prev:
            out[day] = raw["dividends"][day] / prev
        if raw["close"][i] is not None and raw["close"][i] > 0:
            prev = raw["close"][i]
    return out


def ex_dividend_fractions(symbol: str) -> dict[date, float]:
    """Returns a share's ex-dividend fractions from `data/derived/ex_dividends.csv`, keyed by date."""
    with (DERIVED / "ex_dividends.csv").open() as fh:
        return {date.fromisoformat(r["date"]): float(r["fraction"]) for r in csv.DictReader(fh) if r["symbol"] == symbol}


def release_session(accepted: datetime, sessions: list[date]) -> date | None:
    """Returns the first session in `sessions` that opens after the release was accepted at `accepted`.

    The gap of that session prices the release. The time `accepted` is in UTC. The function returns `None` when
    no session opens after it.
    """
    local = accepted.astimezone(NEW_YORK)
    for day in sessions:
        if datetime.combine(day, OPEN_TIME, NEW_YORK) > local:
            return day
    return None


def filings(symbol: str) -> list[datetime]:
    """Returns the sorted, distinct acceptance times of the issuer's 8-K filings that carry Item 2.02, from every submissions file."""
    tickers = json.loads(gzip.decompress((RAW / "sec" / "company_tickers.json.gz").read_bytes()))
    cik = next(row["cik_str"] for row in tickers.values() if row["ticker"] == YAHOO_TICKER.get(symbol, symbol))
    paths = sorted((RAW / "sec").glob(f"CIK{cik:010d}*.json.gz"))
    out = []
    for path in paths:
        body = json.loads(gzip.decompress(path.read_bytes()))
        recent = body["filings"]["recent"] if "filings" in body else body
        for form, items, accepted in zip(recent["form"], recent["items"], recent["acceptanceDateTime"], strict=True):
            if form == "8-K" and "2.02" in items.split(","):
                out.append(datetime.fromisoformat(accepted.replace("Z", "+00:00")))
    return sorted(set(out))


def derive() -> None:
    """Writes the derived files under `data/derived/` from the raw downloads.

    The file `share_days.npz` holds the bar grid, a flag for each release's gap, the symbols and `DAY0`. The grid
    ends on 2026-10-16. The file `ex_dividends.csv` holds each share's ex-dividend fractions. The file
    `earnings_gaps.csv` holds each kept release's acceptance time, gap session and gap in bps.
    """
    n_days = (date(2026, 10, 17) - DAY0).days
    grid = np.full((n_days, len(SHARES), 4), CLOSED, dtype=np.int32)
    earn = np.zeros((n_days, len(SHARES)), dtype=bool)
    rows = []
    for s, symbol in enumerate(SHARES):
        b = bars(load_yahoo(symbol))
        for day, v in b.items():
            if 0 <= (day - DAY0).days < n_days:
                grid[(day - DAY0).days, s] = v
        sessions = sorted(d for d in b if d >= DAY0)
        for accepted in filings(symbol):
            session = release_session(accepted, sessions)
            if session is not None and session in b and (session - accepted.date()).days < 5:
                earn[(session - DAY0).days, s] = True
                rows.append({"symbol": symbol, "accepted_utc": accepted.isoformat(), "gap_session": session.isoformat(),
                             "gap_bps": b[session][0] / 100.0})
    DERIVED.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(DERIVED / "share_days.npz", bars=grid, earnings=earn, symbols=np.array(SHARES), day0=np.array(DAY0.isoformat()))
    with (DERIVED / "ex_dividends.csv").open("w", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["symbol", "date", "fraction"])
        for symbol in SHARES:
            for day, fraction in sorted(dividend_fractions(load_yahoo(symbol)).items()):
                w.writerow([symbol, day.isoformat(), f"{fraction:.6f}"])
    with (DERIVED / "earnings_gaps.csv").open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=["symbol", "accepted_utc", "gap_session", "gap_bps"], lineterminator="\n")
        w.writeheader()
        w.writerows(rows)


def load() -> tuple[np.ndarray, np.ndarray, list[str]]:
    """Returns the bar grid, the earnings flags and the symbols from `share_days.npz`."""
    d = np.load(DERIVED / "share_days.npz")
    return d["bars"], d["earnings"], [str(s) for s in d["symbols"]]

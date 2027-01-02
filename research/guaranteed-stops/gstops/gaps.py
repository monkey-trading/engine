"""Tabulates each market's closure gaps, and the tail ratios that scale them.

The module draws on three records of gaps. Each record has its own number of observations.

- **Hourly.** These are the cap study's hourly bars, which cover 102 weeks from 2024-10-28. A closure's gap is
  the open of the first open hour against the close of the last open hour before it. Futures rolls are replaced
  by `tracks.replace_flagged`. The gap is exact and exists for every market, but the record has only about 100
  weekends.
- **Shares, daily.** A gap is the open of a regular session against the close of the session before it, from
  2016. The table splits the gaps into earnings releases and all other gaps (`shares.py`). The record has about
  2,700 sessions for each share and about 43 earnings releases for each share.
- **Long daily.** These are the portfolio-margin study's daily log closes from 2016. A return across a closure
  also includes the session after the closure, so it overstates the gap. The record sets `tail_ratio`, which
  is the ratio of a market's long-history tail to the tail in the hourly window. The ratio scales the window's
  gaps up, in the same way as the portfolio-margin study scales its weekend values.

This module does not price stops. `stops.py` and `premium.py` do.
"""

import csv
from datetime import date, timedelta

import numpy as np

from gstops import rolls
from gstops.common import DAILY, FUTURES, SHARES
from gstops.tracks import Track, day_of

QUANTILES = (0.5, 0.9, 0.95, 0.99, 0.995)  # The quantiles that `tail_row` reports.
WINDOW = (date(2024, 10, 28), date(2026, 10, 12))  # The first and last dates that count as inside the hourly window, both included.


def closure_gaps(track: Track) -> dict[str, np.ndarray]:
    """Returns a market's log gaps by closure kind, taken at its reopenings.

    The gaps of roll-flagged reopenings are included.
    """
    out: dict[str, list] = {}
    for k in np.flatnonzero(track.reopen >= 0):
        out.setdefault(track.kind[k], []).append(track.open[k] - track.close[track.reopen[k]])
    return {kind: np.array(v) for kind, v in out.items()}


def tail_row(x: np.ndarray) -> dict:
    """Returns a row of statistics of `x`, in bps unless stated.

    The key `n` holds the count, and `mean_abs_bps` holds the mean absolute value.
    The keys `down_q<k>` and `up_q<k>` hold the quantiles, where `k` is the quantile times 1000.
    The keys `down_max` and `up_max` hold the largest values.

    The downside is `-x`, which is the side on which long stops lose. The upside is `x`.
    The function returns only `{"n": 0}` when `x` is empty.
    """
    if len(x) == 0:
        return {"n": 0}
    down, up = -x, x
    row = {"n": len(x), "mean_abs_bps": float(np.mean(np.abs(x)) * 1e4)}
    for q in QUANTILES:
        row[f"down_q{q * 1000:g}"] = float(np.quantile(down, q) * 1e4)
        row[f"up_q{q * 1000:g}"] = float(np.quantile(up, q) * 1e4)
    row["down_max"], row["up_max"] = float(down.max() * 1e4), float(up.max() * 1e4)
    return row


def hourly_table(tracks: list[Track]) -> list[dict]:
    """Returns one row for each market and closure kind in the hourly tracks.

    A daily break is left out unless the market is in `FUTURES`. The `flagged` count is the number of roll-flagged
    reopenings of the market's whole track, not only of the row's kind.
    """
    rows = []
    for t in tracks:
        for kind, x in sorted(closure_gaps(t).items()):
            if kind == "break" and t.symbol not in FUTURES:
                continue
            rows.append({"symbol": t.symbol, "asset_class": t.asset_class, "source": "hourly", "kind": kind, "flagged": int(t.flagged[t.reopen >= 0].sum())} | tail_row(x))
    return rows


def share_table(tracks: list[Track]) -> list[dict]:
    """Returns the shares' daily gaps by closure kind.

    The gaps of earnings releases form their own kind, `earnings`. The kind `all_but_earnings` holds every other
    gap.
    """
    rows = []
    for t in tracks:
        gaps = {}
        for k in np.flatnonzero(t.reopen >= 0):
            gap = t.open[k] - t.close[t.reopen[k]]
            label = "earnings" if t.earnings[k] else t.kind[k]
            gaps.setdefault(label, []).append(gap)
            if t.earnings[k]:
                continue
            gaps.setdefault("all_but_earnings", []).append(gap)
        for kind, x in sorted(gaps.items()):
            rows.append({"symbol": t.symbol, "asset_class": "equity", "source": "daily 2016-", "kind": kind, "flagged": 0} | tail_row(np.array(x)))
    return rows


def load_daily() -> tuple[list[date], list[str], np.ndarray]:
    """Returns the dates, the symbols and the log closes of the portfolio-margin study's daily file.

    A close that the file leaves empty is NaN.
    """
    with DAILY.open() as fh:
        rows = list(csv.reader(fh))
    symbols = rows[0][1:]
    dates = [date.fromisoformat(r[0]) for r in rows[1:]]
    x = np.array([[float(v) if v else np.nan for v in r[1:]] for r in rows[1:]])
    return dates, symbols, x


def spans(dates: list[date], x: np.ndarray, col: int, kind: str | None = None) -> list[tuple[date, str, float]]:
    """Returns the returns across consecutive available closes of the market in column `col`.

    Each item holds the end date, the class and the log return. The class is `weekend` when the earlier close is
    on a Friday and the later close is at least 3 days after it, and `day` otherwise. When `kind` is given, a
    span that touches a roll's artefact window is dropped.
    """
    days = rolls.roll_days(kind, range(2015, 2028)) if kind else []
    ok = np.flatnonzero(np.isfinite(x[:, col]))
    out = []
    for a, b in zip(ok[:-1], ok[1:], strict=True):
        d0, d1 = dates[a], dates[b]
        if kind and any(rolls.in_roll_window(kind, d0 + timedelta(days=i), days) for i in range((d1 - d0).days + 1)):
            continue
        weekend = d0.weekday() == 4 and (d1 - d0).days >= 3
        out.append((d1, "weekend" if weekend else "day", float(x[b, col] - x[a, col])))
    return out


def tail_ratio(dates, symbols, x, symbol: str, q: float = 0.99) -> dict:
    """Returns, for each class of span, the ratio of the long history's tail to the tail in the hourly window.

    The classes are `weekend` and `day`. The tail is the `q` quantile of the absolute closure-spanning return.
    The long history uses every span. The window uses only the spans that end inside `WINDOW`. Each class also
    holds both quantiles and both counts. The default `q` is 0.99.

    A class is left out when the long history has no span of it or the window has none. A market with no
    closures in its own hours, such as a crypto market, therefore has the `day` class only.
    """
    col = symbols.index(symbol)
    rows = spans(dates, x, col, FUTURES.get(symbol))
    out = {}
    for cls in ("weekend", "day"):
        long = np.array([abs(r) for d, c, r in rows if c == cls])
        short = np.array([abs(r) for d, c, r in rows if c == cls and WINDOW[0] <= d <= WINDOW[1]])
        if len(long) and len(short):
            out[cls] = {"n_long": len(long), "n_window": len(short), "q_long": float(np.quantile(long, q)), "q_window": float(np.quantile(short, q)),
                        "ratio": float(np.quantile(long, q) / np.quantile(short, q))}
    return out


def share_tail_ratio(track: Track, q: float = 0.99) -> dict:
    """Returns a share's ratio of the long history's `q` quantile of the absolute closure gap to the window's.

    The gaps cover nights, weekends, holidays and earnings releases. The long history uses every gap of the
    track. The window uses only the gaps that fall inside `WINDOW`. The result also holds both quantiles and both
    counts.
    """
    ks = [k for k in np.flatnonzero(track.reopen >= 0) if track.kind[k] != "break"]
    gaps_ = np.array([abs(track.open[k] - track.close[track.reopen[k]]) for k in ks])
    inside = np.array([WINDOW[0] <= day_of(track.stamp[k]) <= WINDOW[1] for k in ks])
    return {"n_long": len(ks), "n_window": int(inside.sum()), "q_long": float(np.quantile(gaps_, q)), "q_window": float(np.quantile(gaps_[inside], q)),
            "ratio": float(np.quantile(gaps_, q) / np.quantile(gaps_[inside], q))}

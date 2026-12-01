"""Each market's closure gaps and intraday jumps, and what backs each tail estimate.

Three records, each said with its number of observations:

- **hourly**: the cap study's hourly bars (102 weeks from 2024-10-28), where a closure's gap is
  the first open hour's open against the last open hour's close, with futures rolls replaced
  (`tracks.replace_flagged`). The exact gap, for every market, but only about 100 weekends;
- **shares, daily**: a regular session's open against the one before's close, from 2016, split in
  earnings releases and the rest (`shares.py`): 2,700 sessions and about 43 releases a share;
- **long daily**: the portfolio-margin study's daily log closes from 2016, whose return across a
  closure also holds the session after it, so it overstates the gap. It sets the ratio of a
  market's long-history tail to the hourly window's (`tail_ratio`), which scales the window's
  gaps up, as the portfolio-margin study scales its weekend values.
"""

import csv
from datetime import date, timedelta

import numpy as np

from gstops import rolls
from gstops.common import DAILY, FUTURES, SHARES
from gstops.tracks import Track, day_of

QUANTILES = (0.5, 0.9, 0.95, 0.99, 0.995)
WINDOW = (date(2024, 10, 28), date(2026, 10, 12))


def closure_gaps(track: Track) -> dict[str, np.ndarray]:
    """A market's gaps (log) by closure kind, from its reopenings, flagged ones included."""
    out: dict[str, list] = {}
    for k in np.flatnonzero(track.reopen >= 0):
        out.setdefault(track.kind[k], []).append(track.open[k] - track.close[track.reopen[k]])
    return {kind: np.array(v) for kind, v in out.items()}


def tail_row(x: np.ndarray) -> dict:
    """Quantiles of the downside (long stops lose on it) and upside of `x`, in bps, with the count."""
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
    rows = []
    for t in tracks:
        for kind, x in sorted(closure_gaps(t).items()):
            if kind == "break" and t.symbol not in FUTURES:
                continue
            rows.append({"symbol": t.symbol, "asset_class": t.asset_class, "source": "hourly", "kind": kind, "flagged": int(t.flagged[t.reopen >= 0].sum())} | tail_row(x))
    return rows


def share_table(tracks: list[Track]) -> list[dict]:
    """The shares' daily gaps by closure kind, with the earnings releases' apart."""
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
    with DAILY.open() as fh:
        rows = list(csv.reader(fh))
    symbols = rows[0][1:]
    dates = [date.fromisoformat(r[0]) for r in rows[1:]]
    x = np.array([[float(v) if v else np.nan for v in r[1:]] for r in rows[1:]])
    return dates, symbols, x


def spans(dates: list[date], x: np.ndarray, col: int, kind: str | None = None) -> list[tuple[date, str, float]]:
    """Returns across consecutive dated closes of one market: (end date, 'weekend' for a Friday close
    to a later one over a weekend, 'day' otherwise, log return). A span a roll's artefact window
    touches is dropped."""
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
    """The long history's `q` quantile of absolute closure-spanning return over the hourly window's
    own dates, per class ('weekend' and 'day'), with both counts. A market with no closures in its
    own hours (crypto) uses days only."""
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
    """A share's long-history `q` quantile of absolute closure gap (nights, weekends, holidays and earnings releases) over its value on the hourly window's own dates."""
    ks = [k for k in np.flatnonzero(track.reopen >= 0) if track.kind[k] != "break"]
    gaps_ = np.array([abs(track.open[k] - track.close[track.reopen[k]]) for k in ks])
    inside = np.array([WINDOW[0] <= day_of(track.stamp[k]) <= WINDOW[1] for k in ks])
    return {"n_long": len(ks), "n_window": int(inside.sum()), "q_long": float(np.quantile(gaps_, q)), "q_window": float(np.quantile(gaps_[inside], q)),
            "ratio": float(np.quantile(gaps_, q) / np.quantile(gaps_[inside], q))}

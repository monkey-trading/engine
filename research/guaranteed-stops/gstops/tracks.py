"""Builds a market's price path, as the simulator reads it, from the hourly bars or the shares' daily grid.

A track is a sequence of steps that all have the same length, either an hour or a calendar day. An open step has
the bar's open, high, low and close as log levels. A closed step has none, and its levels are NaN.

A closure is a run of closed steps between two open steps. The gap of a closure is the open of the first open step
after it, against the close of the last open step before it. On a calendar-day track, each pair of consecutive
sessions is also a closure, which is the night between them.

The public series of a futures-priced market has a roll artefact. The prices of two contracts differ by their
calendar spread (`rolls.py`). The engine's index is the median of the front contract's quotes plus the sum of every roll's gap, so a
closure across a roll has no gap to find.

`flag_rolls` marks those closures. `replace_flagged` gives each marked closure the gap of the nearest earlier
closure of its kind that no roll touches. The replacement keeps the count and the kinds of the closures, and the
tail of the remaining gaps.

This module does not simulate stops. `sim.py` does.
"""

from dataclasses import dataclass, field
from datetime import datetime, timedelta

import numpy as np

from gstops import rolls
from gstops.common import BARS, FUTURES, SHARES, UNIT, launch_markets, week0

CLOSED = np.iinfo(np.int32).min
BREAK_HOURS = 3       # A closure shorter than this many hours is the futures' daily break, not a session gap.
WEEKEND_HOURS = 40    # A closure of at least this many hours is a holiday or a weekend, not an overnight closure. The value is the lower limit of the `weekend` kind in the launch-caps study's `KINDS`.
LONG_WEEKEND_HOURS = 80  # A closure with a Saturday in it and at least this many hours is a long weekend.
JUMP_RANGES = 6.0     # An open step is a jump step when its range is at least this many times the market's median range.


@dataclass
class Track:
    """One market's path, with a value for each step. The per-step fields have one entry for each step."""

    symbol: str
    asset_class: str
    step_days: float           # a step's length in days
    session_hours: float       # trading hours a step holds (an hour, or a share session's 6.5)
    t: np.ndarray              # each step's start in days from the track's origin
    is_open: np.ndarray
    open: np.ndarray           # The log levels of the bar, NaN on a closed step. The same holds for `high`, `low` and `close`.
    high: np.ndarray
    low: np.ndarray
    close: np.ndarray
    reopen: np.ndarray         # On a reopening step, the index of the last open step before it, otherwise -1.
    kind: list = field(default_factory=list)       # For each step, the closure kind at a reopening, otherwise the empty string.
    flagged: np.ndarray = None                     # For each step, whether it is a reopening that a roll touches.
    earnings: np.ndarray = None                    # For each step, whether its gap is an earnings release's gap.
    stamp: list = field(default_factory=list)      # For each step, the datetime or date at which it starts. Rolls and reports use it.
    week_offset: int = 0                           # The weekday of the origin, with Monday as 0, so that a week id is a calendar week.
    replaced: dict = field(default_factory=dict)   # Maps each reopening step with a replaced roll-flagged gap to the gap before and the gap after the replacement.


def day_of(stamp):
    """Returns the date of a step's start. The stamps of an hourly track are datetimes, and those of a daily track are dates."""
    return stamp.date() if isinstance(stamp, datetime) else stamp


def closure_kind(hours_closed: float, saturday: bool) -> str:
    """Returns the kind of a closure that lasts `hours_closed` hours.

    The argument `saturday` says whether a Saturday lies inside the closure.

    The kinds are `break` (under `BREAK_HOURS`), `overnight` (under `WEEKEND_HOURS`), and `holiday` (longer, with
    no Saturday inside). A closure of at least `WEEKEND_HOURS` hours with a Saturday inside is a `weekend`, or a
    `long_weekend` from `LONG_WEEKEND_HOURS`.
    """
    if hours_closed < BREAK_HOURS:
        return "break"
    if hours_closed < WEEKEND_HOURS:
        return "overnight"
    if not saturday:
        return "holiday"
    return "long_weekend" if hours_closed >= LONG_WEEKEND_HOURS else "weekend"


def build(symbol: str, asset_class: str, bar: np.ndarray, step_days: float, session_hours: float, origin, earnings=None) -> Track:
    """Returns a track from the (N, 4) integer array `bar` of gap, high, low and close, in millionths.

    A step that is shut holds `CLOSED` in the gap column. The gap is against the previous close, and the high, low and close are
    against the open. The track starts at `origin`, and each step lasts `step_days` days. The array `earnings`
    flags the steps whose gap is an earnings release's gap.
    """
    is_open = bar[:, 0] != CLOSED
    b = np.where(is_open[:, None], bar, 0).astype(np.float64) / UNIT
    close = np.cumsum(b[:, 0] + b[:, 3])
    prev = np.concatenate([[0.0], close[:-1]])
    open_ = prev + b[:, 0]
    nan = np.where(is_open, 0.0, np.nan)
    n = len(bar)
    reopen = np.full(n, -1)
    kind = [""] * n
    stamp = [origin + timedelta(days=step_days * k) for k in range(n)]
    last = None
    for k in np.flatnonzero(is_open):
        if last is not None and (k - last > 1 or step_days >= 1):  # On a day track, every session follows a night.
            reopen[k] = last
            hours = (k - last - 1) * step_days * 24
            # On a calendar-day track, the closed days are the nights and weekends between two sessions.
            if step_days >= 1:
                hours = (k - last) * 24 - session_hours
            span = [stamp[j].weekday() for j in range(last + 1, k)] if step_days < 1 else [stamp[j].weekday() for j in range(last, k)]
            kind[k] = closure_kind(hours, 5 in span)
        last = k
    return Track(symbol, asset_class, step_days, session_hours, np.arange(n) * step_days, is_open, open_ + nan, open_ + b[:, 1] + nan,
                 open_ + b[:, 2] + nan, close + nan, reopen, kind, np.zeros(n, dtype=bool),
                 earnings if earnings is not None else np.zeros(n, dtype=bool), stamp, week_offset=origin.weekday())


def hourly_tracks() -> list[Track]:
    """Returns the launch markets' tracks from the cap study's hourly bars, which cover 102 weeks from 2024-10-28.

    A futures market's track has its roll-flagged gaps replaced. A share's track has its ex-dividend drops taken
    out of the gaps.
    """
    data = np.load(BARS)
    bars, names = data["bars"], [str(s) for s in data["symbols"]]
    origin = week0()
    out = []
    for m in launch_markets():
        track = build(m["symbol"], m["asset_class"], bars[:, names.index(m["symbol"])], 1 / 24, 1.0, origin)
        if m["symbol"] in FUTURES:
            flag_rolls(track, FUTURES[m["symbol"]])
            replace_flagged(track)
        if m["symbol"] in SHARES:
            add_back_dividends(track)
        out.append(track)
    return out


def shift_gaps(track: Track, deltas: dict[int, float]) -> None:
    """Adds `deltas[k]` to the gap at each reopening step `k`, and moves every level from that step on by the same amount.

    The change is made in place. A closed step stays NaN.
    """
    new_levels = np.zeros(len(track.t))
    for k, delta in deltas.items():
        new_levels[k] += delta
    shifts = np.cumsum(new_levels)
    for arr in (track.open, track.high, track.low, track.close):
        arr += np.where(track.is_open, shifts, 0.0)


def add_back_dividends(track: Track) -> None:
    """Takes each ex-dividend drop out of the gap at that day's reopening, because the engine pays a dividend as cash.

    Only a reopening on the ex-dividend date is changed. Each dividend is used once.
    """
    from gstops import shares

    fractions = shares.ex_dividend_fractions(track.symbol)
    deltas = {}
    for k in np.flatnonzero(track.reopen >= 0):
        day = track.stamp[k].date()
        if day in fractions:
            deltas[k] = float(np.log1p(fractions.pop(day)))
    shift_gaps(track, deltas)


def flag_rolls(track: Track, kind: str) -> int:
    """Marks the reopenings that are not daily breaks and whose date falls in the artefact window of a roll, and returns their count."""
    days = rolls.roll_days(kind, range(track.stamp[0].year - 1, track.stamp[-1].year + 2))
    count = 0
    for k in np.flatnonzero(track.reopen >= 0):
        if track.kind[k] in ("overnight", "weekend", "long_weekend", "holiday") and rolls.in_roll_window(kind, track.stamp[k].date(), days):
            track.flagged[k] = True
            count += 1
    return count


def replace_flagged(track: Track) -> None:
    """Gives each flagged reopening the gap of the nearest earlier unflagged reopening of the same kind.

    When no such reopening is earlier, it takes the gap of the first unflagged reopening of that kind in the
    track. When the track has none, the gap becomes 0. The path after each replaced gap shifts by the difference.
    The function stores each replaced gap in `track.replaced`.
    """
    donors: dict[str, float] = {}
    first_ok: dict[str, float] = {}
    reopens = list(np.flatnonzero(track.reopen >= 0))
    for k in reopens:
        if not track.flagged[k]:
            first_ok.setdefault(track.kind[k], track.open[k] - track.close[track.reopen[k]])
    deltas = {}
    for k in reopens:
        gap = track.open[k] - track.close[track.reopen[k]]
        if track.flagged[k]:
            target = donors.get(track.kind[k], first_ok.get(track.kind[k], 0.0))
            deltas[k] = target - gap
            track.replaced[int(k)] = (float(gap), float(target))
        else:
            donors[track.kind[k]] = gap
    shift_gaps(track, deltas)

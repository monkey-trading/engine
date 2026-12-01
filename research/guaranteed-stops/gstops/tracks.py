"""A market's price path as the simulator reads it, from the hourly bars or the shares' daily grid.

A track is a sequence of steps of one length (an hour, or a calendar day). An open step has the
bar's open, high, low and close as log levels; a closed step has none. A closure is a run of
closed steps between two open ones, and the gap is the first open step's open against the last
open step's close.

Futures-priced markets carry a roll artefact in the public series, since two contracts' prices
differ by their calendar spread (`rolls.py`); the engine's index adds each roll's gap, so a closure
across a roll has no gap to find. `flag_rolls` marks those closures, and `replace_flagged` gives each
the gap of the nearest earlier closure of its class that no roll touches, which keeps the count and
kinds of closures and the tail of the remaining gaps.
"""

from dataclasses import dataclass, field
from datetime import datetime, timedelta

import numpy as np

from gstops import rolls
from gstops.common import BARS, FUTURES, SHARES, UNIT, launch_markets, week0

CLOSED = np.iinfo(np.int32).min
BREAK_HOURS = 3       # a closure shorter than this is the futures' daily break, not a session gap
WEEKEND_HOURS = 40    # as the launch-caps study's closure kinds
LONG_WEEKEND_HOURS = 80
JUMP_RANGES = 6.0     # an open step is a jump step when its range is this many times the market's median


@dataclass
class Track:
    symbol: str
    asset_class: str
    step_days: float           # a step's length in days
    session_hours: float       # trading hours a step holds (an hour, or a share session's 6.5)
    t: np.ndarray              # each step's start in days from the track's origin
    is_open: np.ndarray
    open: np.ndarray           # log levels, NaN on a closed step
    high: np.ndarray
    low: np.ndarray
    close: np.ndarray
    reopen: np.ndarray         # on a reopening step, the index of the last open step before it, else -1
    kind: list = field(default_factory=list)       # per step: closure kind at a reopening, else ""
    flagged: np.ndarray = None                     # per step: a reopening a roll touches
    earnings: np.ndarray = None                    # per step: the step's gap is an earnings release's
    stamp: list = field(default_factory=list)      # per step: the date it starts (for rolls and reports)
    week_offset: int = 0                           # the origin's weekday (Monday 0), so a week id is a calendar week
    replaced: dict = field(default_factory=dict)   # reopening step -> (gap before, gap after) for each roll-flagged gap replaced


def day_of(stamp):
    """The date of a step's start: an hourly track's stamps are datetimes, a daily one's are dates."""
    return stamp.date() if isinstance(stamp, datetime) else stamp


def closure_kind(hours_closed: float, saturday: bool) -> str:
    if hours_closed < BREAK_HOURS:
        return "break"
    if hours_closed < WEEKEND_HOURS:
        return "overnight"
    if not saturday:
        return "holiday"
    return "long_weekend" if hours_closed >= LONG_WEEKEND_HOURS else "weekend"


def build(symbol: str, asset_class: str, bar: np.ndarray, step_days: float, session_hours: float, origin, earnings=None) -> Track:
    """A track from an (N, 4) int bar array: gap, high, low, close in millionths, `CLOSED` when shut."""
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
        if last is not None and (k - last > 1 or step_days >= 1):  # a day grid's every session follows a night
            reopen[k] = last
            hours = (k - last - 1) * step_days * 24
            # a calendar-day grid's closed days are the nights and weekends between sessions
            if step_days >= 1:
                hours = (k - last) * 24 - session_hours
            span = [stamp[j].weekday() for j in range(last + 1, k)] if step_days < 1 else [stamp[j].weekday() for j in range(last, k)]
            kind[k] = closure_kind(hours, 5 in span)
        last = k
    return Track(symbol, asset_class, step_days, session_hours, np.arange(n) * step_days, is_open, open_ + nan, open_ + b[:, 1] + nan,
                 open_ + b[:, 2] + nan, close + nan, reopen, kind, np.zeros(n, dtype=bool),
                 earnings if earnings is not None else np.zeros(n, dtype=bool), stamp, week_offset=origin.weekday())


def hourly_tracks() -> list[Track]:
    """The launch markets' tracks from the cap study's hourly bars (102 weeks from 2024-10-28)."""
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
    """Adds `deltas[k]` to the gap at each reopening step `k`, moving every level from that step on."""
    new_levels = np.zeros(len(track.t))
    for k, delta in deltas.items():
        new_levels[k] += delta
    shifts = np.cumsum(new_levels)
    for arr in (track.open, track.high, track.low, track.close):
        arr += np.where(track.is_open, shifts, 0.0)


def add_back_dividends(track: Track) -> None:
    """Takes each ex-dividend drop out of the gap at that day's open: the engine pays a dividend as cash."""
    from gstops import shares

    fractions = shares.ex_dividend_fractions(track.symbol)
    deltas = {}
    for k in np.flatnonzero(track.reopen >= 0):
        day = track.stamp[k].date()
        if day in fractions:
            deltas[k] = float(np.log1p(fractions.pop(day)))
    shift_gaps(track, deltas)


def flag_rolls(track: Track, kind: str) -> int:
    """Marks the reopenings of closures of 3 hours or more that a roll's artefact window touches."""
    days = rolls.roll_days(kind, range(track.stamp[0].year - 1, track.stamp[-1].year + 2))
    count = 0
    for k in np.flatnonzero(track.reopen >= 0):
        if track.kind[k] in ("overnight", "weekend", "long_weekend", "holiday") and rolls.in_roll_window(kind, track.stamp[k].date(), days):
            track.flagged[k] = True
            count += 1
    return count


def replace_flagged(track: Track) -> None:
    """Gives each flagged reopening the gap of the nearest earlier unflagged one of its class (the first
    such in the data when none is earlier), shifting the later path by the difference. The gaps replaced
    are kept in `track.replaced`."""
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

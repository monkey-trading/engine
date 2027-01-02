"""Computes when the index of each futures-priced launch market rolls onto its next contract.

The engine's index is the median of the front contract's quotes plus the sum of every roll's gap, so it has no roll jump
(`config/production-genesis.toml`). The public front-month series that this study reads do have one. It is the
calendar spread between the two contracts. A closure across a roll is therefore not a gap that the engine would
see. The rules below are the ones in the genesis header. `tests/test_rolls.py` checks that every roll time that the
genesis lists is one that the rules give. The genesis lists roll times from late 2024 through early 2028.

Each rule gives a roll day and a time of day in UTC. The time is 14:30 for every kind but `index_yen`, which rolls
at 01:00.

    index       8 days before the third Friday of March, June, September and December, 14:30 UTC
    index_yen   8 days before the second Friday of those months, 01:00 UTC
    gold        2 business days before first notice (the last business day of the month before
                delivery) of the contract being left; delivery in Feb, Apr, Jun, Aug, Oct, Dec
    silver      the same, with delivery in Mar, May, Jul, Sep, Dec
    wti         2 business days before the last trade of the contract being left, which is 3
                business days before the 25th of the month before delivery, or 4 when the 25th
                is not a business day; delivery every month

A business day is a weekday that is not in `holidays` for its own year or the next year. Those are CME's holidays.

This module does not read any price data. `tracks.py` uses its roll days to flag the closures that a roll touches.
"""

from datetime import date, datetime, time, timedelta, timezone

from gstops import common  # noqa: F401  (puts the cap study on the import path)
from derive.markets import easter, nth_weekday

QUARTERS = (3, 6, 9, 12)
DELIVERY = {"gold": (2, 4, 6, 8, 10, 12), "silver": (3, 5, 7, 9, 12), "wti": tuple(range(1, 13))}
RULE_TIME = {"index": time(14, 30), "index_yen": time(1, 0), "gold": time(14, 30), "silver": time(14, 30), "wti": time(14, 30)}


def holidays(year: int) -> set[date]:
    """Returns the US holidays of `year`, as observed, which are the days that CME's business days skip.

    A fixed holiday that falls on a Saturday is observed on the Friday before it, and one that falls on a Sunday is
    observed on the Monday after it. The fixed holidays are 1 January, 19 June, 4 July and 25 December. The other
    holidays are the third Monday of January and of February, Good Friday, the last Monday of May, the first Monday
    of September and the fourth Thursday of November. The set can include 31 December of the year before `year`,
    when 1 January falls on a Saturday.
    """
    fixed = [date(year, 1, 1), date(year, 6, 19), date(year, 7, 4), date(year, 12, 25)]
    out = {d + timedelta(days={5: -1, 6: 1}.get(d.weekday(), 0)) for d in fixed}
    return out | {nth_weekday(year, 1, 0, 3), nth_weekday(year, 2, 0, 3), easter(year) - timedelta(days=2),
                  nth_weekday(year, 5, 0, -1), nth_weekday(year, 9, 0, 1), nth_weekday(year, 11, 3, 4)}


def is_business_day(d: date) -> bool:
    """Returns whether `d` is a weekday that is not a holiday of its own year or of the next year."""
    return d.weekday() < 5 and d not in holidays(d.year) and d not in holidays(d.year + 1)


def shift_business(d: date, n: int) -> date:
    """Returns `d` moved by `n` business days, earlier when `n` is negative.

    The day `d` itself need not be a business day.
    """
    step = 1 if n > 0 else -1
    while n != 0:
        d += timedelta(days=step)
        if is_business_day(d):
            n -= step
    return d


def last_business_day(year: int, month: int) -> date:
    """Returns the last business day of the given month."""
    d = date(year + month // 12, month % 12 + 1, 1) - timedelta(days=1)
    return d if is_business_day(d) else shift_business(d, -1)


def first_notice(year: int, month: int) -> date:
    """Returns the first notice day of the contract that delivers in `month`, which is the last business day of the month before."""
    return last_business_day(year - (month == 1), (month - 2) % 12 + 1)


def last_trade(year: int, month: int) -> date:
    """Returns the last trading day of the WTI contract that delivers in `month`.

    It is 3 business days before the 25th of the month before delivery, or 4 business days before it when the
    25th is not a business day.
    """
    y, m = year - (month == 1), (month - 2) % 12 + 1
    the25 = date(y, m, 25)
    return shift_business(the25, -3) if is_business_day(the25) else shift_business(the25, -4)


def roll_days(kind: str, years: range) -> list[date]:
    """Returns, in date order, the days on which the index rolls under the rule of `kind`.

    The days are those for contracts that deliver in `years`. The function raises `ValueError` for an unknown
    `kind` when `years` is not empty.
    """
    out = []
    for y in years:
        if kind in ("index", "index_yen"):
            for m in QUARTERS:
                friday = nth_weekday(y, m, 4, 3 if kind == "index" else 2)
                out.append(friday - timedelta(days=8))
        elif kind in ("gold", "silver"):
            for m in DELIVERY[kind]:
                out.append(shift_business(first_notice(y, m), -2))
        elif kind == "wti":
            for m in DELIVERY[kind]:
                out.append(shift_business(last_trade(y, m), -2))
        else:
            raise ValueError(kind)
    return sorted(out)


def roll_times(kind: str, years: range) -> list[datetime]:
    """Returns the roll days of `roll_days` as UTC times of day, at the time that the rule of `kind` sets."""
    return [datetime.combine(d, RULE_TIME[kind], timezone.utc) for d in roll_days(kind, years)]


def artefact_end(kind: str, roll: date) -> date:
    """Returns the last day on which a front-month stand-in series may still switch contract for the roll on `roll`.

    For an index, that day is the contract's expiry, 8 days after the roll. For a commodity, it is 7 days after
    the roll.
    """
    return roll + timedelta(days=8 if kind.startswith("index") else 7)


def in_roll_window(kind: str, day: date, rolls: list[date]) -> bool:
    """Returns whether `day` falls within any roll's artefact window, from the roll day to the window's last day."""
    return any(r <= day <= artefact_end(kind, r) for r in rolls)

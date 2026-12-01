"""When each futures-priced launch market's index rolls onto its next contract.

The engine's index adds each roll's gap to the older contract, so it carries no roll jump
(`config/production-genesis.toml`). The public front-month series this study reads do carry one,
as the calendar spread between two contracts, so a closure across a roll is not a gap the engine
would see. The rules are the genesis header's, and `tests/test_rolls.py` holds them to the roll
times the genesis lists from 2026 to 2028.

    index       8 days before the third Friday of March, June, September and December, 14:30 UTC
    index_yen   8 days before the second Friday of those months, 01:00 UTC
    gold        2 business days before first notice (the last business day of the month before
                delivery) of the contract being left; delivery in Feb, Apr, Jun, Aug, Oct, Dec
    silver      the same, with delivery in Mar, May, Jul, Sep, Dec
    wti         2 business days before the last trade of the contract being left, which is 3
                business days before the 25th of the month before delivery, or 4 when the 25th
                is not a business day; delivery every month

A business day is a weekday that is not a US holiday (CME's).
"""

from datetime import date, datetime, time, timedelta, timezone

from gstops import common  # noqa: F401  (puts the cap study on the import path)
from derive.markets import easter, nth_weekday

QUARTERS = (3, 6, 9, 12)
DELIVERY = {"gold": (2, 4, 6, 8, 10, 12), "silver": (3, 5, 7, 9, 12), "wti": tuple(range(1, 13))}
RULE_TIME = {"index": time(14, 30), "index_yen": time(1, 0), "gold": time(14, 30), "silver": time(14, 30), "wti": time(14, 30)}


def holidays(year: int) -> set[date]:
    """US holidays (observed): the days CME's business days skip."""
    fixed = [date(year, 1, 1), date(year, 6, 19), date(year, 7, 4), date(year, 12, 25)]
    out = {d + timedelta(days={5: -1, 6: 1}.get(d.weekday(), 0)) for d in fixed}
    return out | {nth_weekday(year, 1, 0, 3), nth_weekday(year, 2, 0, 3), easter(year) - timedelta(days=2),
                  nth_weekday(year, 5, 0, -1), nth_weekday(year, 9, 0, 1), nth_weekday(year, 11, 3, 4)}


def is_business_day(d: date) -> bool:
    return d.weekday() < 5 and d not in holidays(d.year) and d not in holidays(d.year + 1)


def shift_business(d: date, n: int) -> date:
    """`d` moved by `n` business days (negative: earlier); `d` itself need not be one."""
    step = 1 if n > 0 else -1
    while n != 0:
        d += timedelta(days=step)
        if is_business_day(d):
            n -= step
    return d


def last_business_day(year: int, month: int) -> date:
    d = date(year + month // 12, month % 12 + 1, 1) - timedelta(days=1)
    return d if is_business_day(d) else shift_business(d, -1)


def first_notice(year: int, month: int) -> date:
    """First notice day of the contract delivering in `month`: the last business day of the month before."""
    return last_business_day(year - (month == 1), (month - 2) % 12 + 1)


def last_trade(year: int, month: int) -> date:
    """WTI's last trade of the contract delivering in `month`."""
    y, m = year - (month == 1), (month - 2) % 12 + 1
    the25 = date(y, m, 25)
    return shift_business(the25, -3) if is_business_day(the25) else shift_business(the25, -4)


def roll_days(kind: str, years: range) -> list[date]:
    """The days the index rolls under `kind`'s rule, in order, for contracts delivering in `years`."""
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
    return [datetime.combine(d, RULE_TIME[kind], timezone.utc) for d in roll_days(kind, years)]


def artefact_end(kind: str, roll: date) -> date:
    """The last day a front-month stand-in series may still switch contract for the roll on `roll`:
    the contract's expiry for an index (8 days on), and for a commodity a week after the roll."""
    return roll + timedelta(days=8 if kind.startswith("index") else 7)


def in_roll_window(kind: str, day: date, rolls: list[date]) -> bool:
    """Whether `day` falls from a roll through the end of its artefact window."""
    return any(r <= day <= artefact_end(kind, r) for r in rolls)

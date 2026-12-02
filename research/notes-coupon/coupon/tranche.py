"""The notes' tranche through the house's daily results: the coupon, the epoch close and the notes' value.

The engine's order each staking epoch (a day) is: the coupon accrues into every holding to the epoch's
end, then the close distributes the junior equity above the liquidity floor. A note's value is
`min(1, max(0, NAV) / claims)`, NAV gross, so the junior equity is `NAV - claims` and the notes lose
only once it is negative. This module carries those rules over a house result per day, a path at a time
and vectorised over paths:

    junior_before = junior + result - coupon      # the coupon raises the claims, not NAV
    paid          = max(junior_before - floor, 0) # what the close distributes, the stakers' and the operator's
    junior        = junior_before - paid

`result` is the day's change in the house's NAV with nothing distributed (`sim.run` with no sweep), so
the tranche sees the same days the house has whatever the notes do.
"""

from dataclasses import dataclass

import numpy as np

from coupon.common import YEAR_DAYS

STAKERS_SHARE = 0.8  # the operator in effect takes a fifth of each distribution while rotation is on


@dataclass(frozen=True)
class Tranche:
    floor: float  # the junior equity every close leaves, the liquidity floor
    claims: float  # the notes' claims at the start
    rate_bps: float  # the coupon with the holders' boost, bps a year: coupon x (1 + boost)


def run(t: Tranche, result: np.ndarray, dip: np.ndarray | None = None) -> dict:
    """Carries the tranche through `result`, (paths, days), the house's NAV change each day. The
    house starts at the floor with every claim outstanding. `dip` (paths,) is how far the path's lowest
    hourly NAV fell below its lowest daily close (`analysis.daily_results`), taken against the deepest junior
    equity.

    Returns, per path: `paid` and `held` (days ending below the floor, so with nothing distributed), `episode` (the longest run of
    days ending below the floor), `depth` (the deepest shortfall below the floor, a share of it),
    `impaired` (the largest share of its claims the notes lost, at the daily closes and with `dip`) and
    the totals `coupon`."""
    paths, days = result.shape
    claims = np.full(paths, float(t.claims))
    junior = np.full(paths, float(t.floor))
    daily = t.rate_bps / 1e4 / YEAR_DAYS
    paid = np.zeros(paths)
    coupon = np.zeros(paths)
    below = np.zeros(paths, dtype=int)
    episode = np.zeros(paths, dtype=int)
    held = np.zeros(paths, dtype=int)
    depth = np.zeros(paths)
    lowest = np.full(paths, np.inf)  # the junior equity before each close, at its lowest
    for d in range(days):
        accrued = claims * daily
        claims = claims + accrued
        coupon += accrued
        before = junior + result[:, d] - accrued
        lowest = np.minimum(lowest, before)
        out = np.maximum(before - t.floor, 0.0)
        junior = before - out
        paid += out
        short = junior < t.floor * (1 - 1e-9)  # below the floor beyond float rounding
        below = np.where(short, below + 1, 0)
        episode = np.maximum(episode, below)
        held += short
        depth = np.maximum(depth, np.maximum(t.floor - junior, 0.0) / t.floor)
    deepest = lowest - (0.0 if dip is None else dip)
    impaired = np.where(claims > 0, np.clip(-deepest / np.maximum(claims, 1e-9), 0.0, 1.0), 0.0)
    return {"paid": paid, "coupon": coupon, "held": held, "episode": episode, "depth": depth, "impaired": impaired, "claims": claims}


def chain(daily: np.ndarray, dip: np.ndarray, draws: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Years of days from independent segments: row i of `draws`, (years, segments), names the path
    each of its segments takes from `daily`, (paths, days). Returns (years, segments * days) results
    and each year's largest hourly dip."""
    years, segments = draws.shape
    return daily[draws].reshape(years, segments * daily.shape[1]), dip[draws].max(axis=1)


def episode_share(episode: np.ndarray, days: int) -> float:
    """The share of paths with a run of at least `days` consecutive days ending below the floor."""
    return float((episode >= days).mean())


def quiet_recovery(rate_bps: float, claims: float, quiet_days: int, income_per_day: float) -> dict:
    """A house that earns nothing for `quiet_days` and then `income_per_day` a day, with the claims
    compounding at `rate_bps` a year: the junior equity's shortfall at the end of the quiet stretch
    and the days after it to close it. The coupon is the only change in the junior equity while quiet,
    and the house's income then closes the gap net of that day's coupon."""
    daily = rate_bps / 1e4 / YEAR_DAYS
    owed = claims * ((1 + daily) ** quiet_days - 1)
    grown = claims * (1 + daily) ** quiet_days
    net = income_per_day - grown * daily
    days = float("inf") if net <= 0 else owed / net
    return {"shortfall": owed, "recovery_days": days, "claims": grown}

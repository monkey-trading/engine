"""This module carries the notes' tranche through the house's daily results: the coupon, the epoch close and the notes' value.

The engine does two things in order in each staking epoch, which lasts a day. The coupon accrues into every holding up to
the epoch's end. The close then distributes the junior equity above the liquidity floor.

A note's value is `min(1, max(0, NAV) / claims)`, where NAV is the gross NAV. The junior equity is therefore `NAV - claims`,
and the notes lose only once it is negative.

This module carries those rules over the house's result for each day. It processes one day at a time and is vectorised
over paths:

    junior_before = junior + result - coupon      # the coupon raises the claims, not NAV
    paid          = max(junior_before - floor, 0) # what the close distributes, the stakers' and the operator's
    junior        = junior_before - paid

`result` is the day's change in the house's NAV with nothing distributed (`sim.run` with no sweep). The tranche therefore
sees the same days that the house has, whatever the notes do.

This module does not simulate the house. `coupon/sim.py` does that."""

from dataclasses import dataclass

import numpy as np

from coupon.common import YEAR_DAYS

STAKERS_SHARE = 0.8  # The stakers' share of each distribution. The operator in effect takes the other fifth while rotation is on.


@dataclass(frozen=True)
class Tranche:
    floor: float  # The junior equity that every close leaves, which is the liquidity floor.
    claims: float  # The notes' claims at the start.
    rate_bps: float  # The coupon with the holders' boost, in basis points a year. It is the coupon times one plus the boost.


def run(t: Tranche, result: np.ndarray, dip: np.ndarray | None = None) -> dict:
    """Carries the tranche through `result`, and returns the measures of each path.

    `result` has the shape (paths, days) and holds the change in the house's NAV on each day. The house starts at the floor
    with every claim outstanding. `dip` has the shape (paths,). It is how far the path's lowest hourly NAV fell below its
    lowest daily close (`analysis.daily_results`), and it is taken against the deepest junior equity.

    The result holds these arrays, one value for each path:

    - `paid` is the total that the closes distributed.
    - `coupon` is the total coupon that accrued.
    - `held` is the number of days that ended below the floor, on which nothing was distributed.
    - `episode` is the longest run of days that ended below the floor.
    - `depth` is the deepest shortfall below the floor, as a share of the floor.
    - `impaired` is the largest share of its claims that the notes lost, at the daily closes and with `dip`.
    - `claims` is the notes' claims at the end, with the coupon accrued."""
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
    lowest = np.full(paths, np.inf)  # The lowest value of the junior equity before a close.
    for d in range(days):
        accrued = claims * daily
        claims = claims + accrued
        coupon += accrued
        before = junior + result[:, d] - accrued
        lowest = np.minimum(lowest, before)
        out = np.maximum(before - t.floor, 0.0)
        junior = before - out
        paid += out
        short = junior < t.floor * (1 - 1e-9)  # The junior equity is below the floor by more than float rounding.
        below = np.where(short, below + 1, 0)
        episode = np.maximum(episode, below)
        held += short
        depth = np.maximum(depth, np.maximum(t.floor - junior, 0.0) / t.floor)
    deepest = lowest - (0.0 if dip is None else dip)
    impaired = np.where(claims > 0, np.clip(-deepest / np.maximum(claims, 1e-9), 0.0, 1.0), 0.0)
    return {"paid": paid, "coupon": coupon, "held": held, "episode": episode, "depth": depth, "impaired": impaired, "claims": claims}


def chain(daily: np.ndarray, dip: np.ndarray, draws: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Returns years of days built from independent segments, and each year's largest hourly dip.

    Row i of `draws`, which has the shape (years, segments), names the path that each of its segments takes from `daily`,
    which has the shape (paths, days). The results have the shape (years, segments * days)."""
    years, segments = draws.shape
    return daily[draws].reshape(years, segments * daily.shape[1]), dip[draws].max(axis=1)


def episode_share(episode: np.ndarray, days: int) -> float:
    """Returns the share of paths that have a run of at least `days` consecutive days that end below the floor."""
    return float((episode >= days).mean())


def quiet_recovery(rate_bps: float, claims: float, quiet_days: int, income_per_day: float) -> dict:
    """Returns the shortfall and the recovery time of a house that earns nothing for `quiet_days` and then `income_per_day` a day.

    The claims compound at `rate_bps` a year. The result holds three values:

    - `shortfall` is the junior equity's shortfall at the end of the quiet stretch.
    - `recovery_days` is the number of days after the quiet stretch that the income needs to close the shortfall.
    - `claims` is the claims at the end of the quiet stretch.

    The coupon is the only change in the junior equity while the house is quiet. After that, the house's income closes
    the gap net of that day's coupon. The recovery time is infinite when the income does not exceed that coupon."""
    daily = rate_bps / 1e4 / YEAR_DAYS
    owed = claims * ((1 + daily) ** quiet_days - 1)
    grown = claims * (1 + daily) ** quiet_days
    net = income_per_day - grown * daily
    days = float("inf") if net <= 0 else owed / net
    return {"shortfall": owed, "recovery_days": days, "claims": grown}

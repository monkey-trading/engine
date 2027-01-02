"""Defines the profit fee that falls with holding time, with its schedule, how a hold is measured, and what it costs.

The fee schedule gives a fee for each hold length. The fee falls to the standard 10% (`BASE`). The
schedule is calibrated from the year totals of the latency strategy (`calib/latency.py`). The calibration
works at each hold length. It finds the lowest fee at which no threshold `theta` takes more than a budget a day:

    fee >= 1 - (negative + budget * 365 / size) / positive

The calibration runs twice. The first run is for an honest node's lead of 0.25 s. Its budget is near
zero (`FAST_BUDGET` in `run.py`, $10,000 a day), so that a fast trader at the best price makes almost
nothing. The second run is for the price-lag bound of 3 s. Its budget is the launch criterion's budget,
which is the operator's honest share a day. The schedule takes the larger of the two fees at each hold
and makes the result fall with the hold. It rounds each fee up to a whole 5% and interpolates linearly
in the logarithm of the hold between the measured hold lengths.

A hold is measured on the position, not on its lots:
- Opening a position sets the position's open time to the current time.
- Adding to a position moves the open time to the size-weighted average of the old open time and the
  current time. The entry price is averaged in the same way. Adding therefore cannot reset the clock or
  age a fresh lot (`HoldClock.add`).
- A partial close realises its profit at the hold since the open time, and leaves the open time as it
  is (`HoldClock.close`).
- A reversal closes the whole position at its hold and opens the remainder at the current time.
- A close-out is a close. A close-out that realises a profit pays the fee at its hold. A close-out
  that realises a loss pays no fee.

An aged position that a trader trades in small slices keeps an old open time, because each add moves the
open time only by the slice's share. Suppose a trader closes a tenth of the position and adds it back
every 10 s. Each slice's profit then pays at a hold of 100 s (`gamed_age`). The fee at that hold is what
such a trader pays, on a tenth of the size.

This module does not measure the strategy's year totals. `calib/latency.py` measures them, and `run.py`
chooses the budgets.
"""

from dataclasses import dataclass

import numpy as np

BASE = 0.10
STEP = 0.05
# The launch schedule as the engine's table of (hold in seconds, fee share) points. The fee is 100% up
# to a hold of 1 s and falls to 10% at a hold of 15 minutes. The engine interpolates linearly between
# the points and rounds the fee up to the basis point. The table is never below the log-linear curve
# between its end points, and is at most 0.81 percentage points above it.
D3_POINTS = ((1.0, 1.0), (2.0, 0.9083), (4.0, 0.8166), (7.5, 0.7335), (15.0, 0.6418), (30.0, 0.55), (60.0, 0.4583),
             (120.0, 0.3666), (240.0, 0.2749), (450.0, 0.1918), (900.0, 0.10))
# The volume tiers' discounts on the base fee at launch, for tiers 0 to 3. Tiers 2 and 3 pay 9% and 8%
# past the end of the curve.
LAUNCH_DISCOUNTS = (0.0, 0.0, 0.10, 0.20)


def curve_points(held_to_s: float, until_s: float, points: int = 11) -> tuple:
    """Returns a hold curve as a table of (hold, fee) points.

    The fee is the full fee up to `held_to_s`. It then falls linearly in the logarithm of the hold to
    `BASE` at `until_s`. The table has `points` log-spaced holds, and each fee is rounded up to the basis
    point. The table is on or above the log-linear curve when it is interpolated linearly in the hold, as `d7` does.
    """
    holds = np.exp(np.linspace(np.log(held_to_s), np.log(until_s), points))
    holds[0], holds[-1] = held_to_s, until_s
    fees = 1 - (1 - BASE) * np.log(holds / held_to_s) / np.log(until_s / held_to_s)
    return tuple((float(h), float(np.ceil(f * 1e4 - 1e-9) / 1e4)) for h, f in zip(holds, fees))


def d7(hold_s, base: float = BASE, discount: float = 0.0, points: tuple = D3_POINTS) -> np.ndarray:
    """Returns the fee share at `hold_s`, which is `max(base x (1 - discount), C(hold))`.

    This is the fee function of the volume tiers. The discount is the tier's discount on the base fee.

    `C` is the engine's table `points`. Below the first hold, `C` is the first fee. Between the points, it
    is linear in the hold and rounded up to the basis point. At and past the last hold, `C` is zero, so
    the discounted base fee alone applies.
    """
    hold = np.asarray(hold_s, dtype=float)
    holds = np.array([h for h, _ in points])
    fees = np.array([f for _, f in points]) * 1e4
    curve = np.where(hold >= holds[-1], 0.0, np.ceil(np.interp(hold, holds, fees, left=fees[0]) - 1e-9))
    return np.maximum(curve / 1e4, base * (1 - discount))


def required(year: dict, size: float, budget_per_day: float) -> dict[float, float]:
    """Returns, for each hold, the lowest fee at which no theta's take over the year passes the budget.

    `year` maps (hold, theta) to (positive, negative) year sums per unit of size. `budget_per_day` is in
    dollars and `size` is the notional in dollars. The fee is at least `BASE` and at most 1.
    """
    out = {}
    for hold in sorted({k[0] for k in year}):
        need = BASE
        for (h, _), (pos, neg) in year.items():
            if h != hold or pos <= 0:
                continue
            need = max(need, 1 - (neg + budget_per_day * 365 / size) / pos)
        out[hold] = min(1.0, need)
    return out


def envelope(*requirements: dict[float, float]) -> dict[float, float]:
    """Returns the larger requirement at each hold, made to fall with the hold and rounded up to whole 5%.

    The result is at most 1.

    A hold that a requirement omits counts as `BASE` for that requirement.
    """
    holds = sorted(set().union(*requirements))
    raw = [max(r.get(h, BASE) for r in requirements) for h in holds]
    falling = np.maximum.accumulate(raw[::-1])[::-1]
    return {h: float(min(1.0, np.ceil(f / STEP - 1e-9) * STEP)) for h, f in zip(holds, falling)}


def fee_at(schedule: dict[float, float], hold_s) -> np.ndarray:
    """Returns the schedule's fee at `hold_s`.

    The fee is linear in the logarithm of the hold between the schedule's points. Below the first point, it is
    the first point's fee. Past the last point, it is `BASE`. A hold below 0.001 s counts as 0.001 s.
    """
    holds = np.array(sorted(schedule), dtype=float)
    fees = np.array([schedule[h] for h in holds])
    x = np.log(np.maximum(np.asarray(hold_s, dtype=float), 1e-3))
    return np.interp(x, np.log(holds), fees, left=fees[0], right=BASE)


def schedule_take(year: dict, size: float, schedule: dict[float, float]) -> dict[float, float]:
    """Returns, for each hold, the largest take a day that any theta makes under `schedule`."""
    out = {}
    for hold in sorted({k[0] for k in year}):
        f = float(fee_at(schedule, hold))
        out[hold] = max(((1 - f) * pos - neg) * size / 365 for (h, _), (pos, neg) in year.items() if h == hold)
    return out


def honest_cost(holding_rows: list[dict], schedule: dict[float, float] | None, points: int = 64, from_s: float = 0.0,
                to_s: float = float("inf"), fee_fn=None) -> dict:
    """Returns what the schedule costs ordinary flow, over the holds in `[from_s, to_s)`.

    The result has two keys. `share_of_profit_over_base` is the share of honest gross profit that pays more
    than `BASE`. `extra_fee_share_of_profit` is the extra fee above `BASE` as a share of honest gross profit.
    `schedule` may be `None` only when `fee_fn` is given. The ordinary flow is the holding-time profile of the cap calibration's client flow.
    Each row of the profile gives a bucket's share of notional, with holds log-uniform inside the bucket.
    The first bucket starts at half a second, and an open last bucket ends at four times its start. Each
    hold's gross profit is taken as proportional to the notional times the square root of the hold, which is
    the expected gain of a position with zero edge.

    The target client's holds are 15 minutes or more, so a caller can pass that as `from_s`. The shorter
    holds are the flow that the schedule is meant to make uneconomic. When `fee_fn` is given, `fee_fn(holds)`
    gives the fees in place of `schedule`'s.
    """
    profit, over, extra = 0.0, 0.0, 0.0
    for r in holding_rows:
        lo0, hi0 = max(float(r["hold_from_s"]), 0.5), float(r["hold_to_s"])
        hi0 = hi0 if np.isfinite(hi0) else lo0 * 4
        lo, hi = max(lo0, from_s), min(hi0, to_s)
        if hi <= lo:
            continue
        # The bucket's notional is log-uniform over its holds, so the part inside the range keeps its
        # share of the bucket's log-width.
        r = dict(r, notional_share=float(r["notional_share"]) * np.log(hi / lo) / np.log(hi0 / lo0))
        holds = np.exp(np.linspace(np.log(lo), np.log(hi), points))
        weight = float(r["notional_share"]) * np.sqrt(holds) / points
        f = fee_fn(holds) if fee_fn else fee_at(schedule, holds)
        profit += weight.sum()
        over += weight[f > BASE + 1e-9].sum()
        extra += (weight * (f - BASE)).sum()
    return {"share_of_profit_over_base": float(over / profit), "extra_fee_share_of_profit": float(extra / profit)}


def family(peak: float, until_s: float, from_s: float = 1.0) -> dict[float, float]:
    """Returns a schedule at `peak` up to `from_s` that falls linearly in the logarithm of the hold to `BASE`
    at `until_s`.

    A `peak` at or below `BASE`, or an `until_s` at or below `from_s`, gives the flat standard fee.
    """
    if peak <= BASE or until_s <= from_s:
        return {from_s: BASE}
    return {from_s: peak, until_s: BASE}


@dataclass
class HoldClock:
    """A position's signed quantity and open time in seconds, which the holding-time fee needs."""

    qty: float = 0.0
    opened: float = 0.0

    def add(self, qty: float, now: float) -> None:
        """Grows the position by `qty` at `now`.

        Raises `ValueError` when `qty` has the opposite sign to the position, because that is a reduction.
        """
        if self.qty == 0:
            self.qty, self.opened = qty, now
            return
        if np.sign(qty) != np.sign(self.qty):
            raise ValueError("an add has the position's sign; a reduction is a close")
        total = self.qty + qty
        self.opened = (abs(self.qty) * self.opened + abs(qty) * now) / abs(total)
        self.qty = total

    def close(self, qty: float, now: float) -> float:
        """Reduces the position by `qty` and returns the hold at which the closed part's profit pays.

        The open time stays as it was, unless the position becomes flat, which resets it to zero. Raises
        `ValueError` when `qty` has the position's sign or is larger than the position.
        """
        if np.sign(qty) == np.sign(self.qty) or abs(qty) > abs(self.qty) + 1e-12:
            raise ValueError("a close is opposite the position and at most its size")
        hold = now - self.opened
        self.qty += qty
        if abs(self.qty) < 1e-12:
            self.qty, self.opened = 0.0, 0.0
        return hold

    def trade(self, qty: float, now: float) -> float | None:
        """Applies a fill at `now`, which is an add, a close, or a reversal.

        A reversal closes the whole position and adds the remainder at `now`. Returns the hold at which a
        realised profit pays, or `None` when the fill closed nothing.
        """
        if self.qty == 0 or np.sign(qty) == np.sign(self.qty):
            self.add(qty, now)
            return None
        if abs(qty) <= abs(self.qty):
            return self.close(qty, now)
        rest = qty + self.qty
        hold = self.close(-self.qty, now)
        self.add(rest, now)
        return hold


def gamed_age(position_over_slice: float, interval_s: float) -> float:
    """Returns the hold at which a slice's profit pays in the steady state.

    In the steady state, a slice of `1 / position_over_slice` of the position is closed and added back every
    `interval_s`. Each add pulls the open time toward the current time by the slice's share. The position's
    age after an add therefore settles at `(ratio - 1) * interval`, where `ratio` is `position_over_slice`.
    A close one interval later pays at `ratio * interval`, which is the value returned.
    """
    return position_over_slice * interval_s

"""This module simulates accounts on the cap study's hourly bars.

Each account holds a book for one week, and the simulator values it under both rules.

Each account opens at `N0`, the signed USD notionals of the members of one group. Its equity is its initial
requirement under the rule, at the tier's margin floor. Both rules therefore hold the same positions, and the
portfolio rule's lower requirement shows as higher leverage.

The simulator marks the account every hour at the hour's close, including the gap and the move inside the
bar. It checks the account only in hours in which every member is open. If the equity is below the close-out
level times the requirement, the simulator closes the whole account. The requirement is the one under the same
rule, at the market's own bands and with no tier floor. The engine closes an offset group whole while its held
members can all close. With one group in the account, that is the least close that restores the level.
A weekend gap starts at the last open hour before a run of 40 or more hours in which at least one member is
closed. At that hour, the threshold is the larger of two values. One is the close-out level times the
requirement. The other is the weekend requirement in full.

A close pays the fill spreads, at the bands of `Spec.spreads` for the size of the notional. It also pays the
profit fee, 10% of each leg's realised gain after the spread, at the marks. An account that survives the week
closes at the end on the same terms.

An account's equity cannot fall below zero, because the loss past it is the house's. This is negative balance
protection. The house's result is therefore the client's loss, capped at its balance, including the spreads
and fees that the client paid. The simulator reads only the hour's close. A move inside an hour that the close
does not show is unseen by both rules alike.

This module does not choose the books or the tiers, which `groups`, `coverage` and `extra` do.
"""

import numpy as np

from pm import model

FEE = 0.10
WEEK = 168


class Window:
    """The returns, the open hours and the weekend-gap starts of a set of members over the whole history.

    `ret` is each member's return in an hour, which is zero when the member is closed. `all_open` marks the
    hours in which every member is open. `gap_start` marks the last open hour before a run of 40 or more hours
    in which at least one member is closed. `starts` lists the hours in which every member is open, at which a
    week of history still follows.
    """

    def __init__(self, hr, members: list[str]):
        from caps.gaps import closures

        from pm.hourly import CLOSED

        self.members = list(members)
        cols = [hr.index[m] for m in members]
        b = hr.bars[:, cols]
        self.open = (b[..., 0] != CLOSED)
        self.ret = np.where(self.open, b[..., 0].astype(float) + b[..., 3], 0.0) / 1e6
        self.all_open = self.open.all(axis=1)
        gap_start = np.zeros(hr.hours, bool)
        for last, reopen in closures(self.all_open):
            if reopen - last - 1 >= 40:
                gap_start[last] = True
        self.gap_start = gap_start
        self.starts = np.flatnonzero(self.all_open[: hr.hours - WEEK - 1])


def simulate(w: Window, specs, params, rule: str, members: list[str], n0: np.ndarray, start: np.ndarray, tier_floor: float, level: float = 0.5) -> dict:
    """Returns the result of holding each account's book for one week.

    `n0` has one row for each account and one column for each member. `start` holds the opening hour of each
    account. `rule` is `bands` or `portfolio`. The result has the keys `e0`, `gross`, `closed_out`,
    `past_balance` and `house`. They are the opening equity, the gross notional, whether the account was closed
    out, the loss past the balance, and the house's result. `house` is positive when the account ends below its
    opening equity.
    """
    a, k = n0.shape

    def req(n, floor, weekend=False):
        book = {m: n[:, i] for i, m in enumerate(members)}
        if rule == "bands":
            # In protocol version V60 and later, only a market with a weekend rate has a gap-start check.
            if weekend:
                return sum(model.staircase(specs[m].bands, book[m], specs[m].weekend) for m in members if specs[m].weekend > 0)
            return model.per_position(specs, book, floor)
        return model.requirement(specs, params, book, floor, weekend)

    e0 = req(n0, tier_floor)
    gross0 = np.abs(n0).sum(axis=1)
    cum = np.zeros((a, k))
    alive = np.ones(a, bool)
    closed_out = np.zeros(a, bool)
    final = np.zeros(a)
    for t in range(1, WEEK + 1):
        idx = start + t
        cum += w.ret[idx]
        n = n0 * np.exp(cum)
        eq = e0 + (n - n0).sum(axis=1)
        check = alive & w.all_open[idx]
        thr = level * req(n, 0.0)
        gs = w.gap_start[idx]
        thr = np.where(gs, np.maximum(thr, req(n, 0.0, weekend=True)), thr)
        hit = check & (eq < thr)
        if hit.any():
            final[hit] = _close(specs, members, n[hit], n0[hit], eq[hit])
            closed_out |= hit
            alive &= ~hit
    # At the week's end, every account that is left closes on the same terms.
    n = n0 * np.exp(cum)
    eq = e0 + (n - n0).sum(axis=1)
    final[alive] = _close(specs, members, n[alive], n0[alive], eq[alive])
    result = np.maximum(final, 0.0)  # The balance after the close. The house takes the rest.
    return {
        "e0": e0, "gross": gross0, "closed_out": closed_out,
        "past_balance": np.maximum(-final, 0.0), "house": -(result - e0),
    }


def _close(specs, members, n, n0, eq):
    """Returns the equity after closing every leg, less the fill spreads and the profit fee on each leg's gain."""
    cost = sum(model.spread_cost(specs[m], n[:, i]) for i, m in enumerate(members))
    gains = sum(np.maximum((n[:, i] - n0[:, i]) - model.spread_cost(specs[m], n[:, i]), 0.0) for i, m in enumerate(members))
    return eq - cost - FEE * gains


def simulate_shut(w: Window, specs, params, rule: str, members: list[str], n0: np.ndarray, start: np.ndarray, tier_floor: float, shut_hours: int, level: float = 0.5) -> dict:
    """Returns the same result as `simulate` for a pair, with the second member shut for its first `shut_hours` hours.

    While the member is shut, its mark stays at the last value, and its moves arrive at the end of the outage.
    Only the first leg can close, and the shut leg waits. The first leg is checked against the normal
    threshold, which counts the shut leg at its last mark. The weekend-gap check does not apply while the member
    is shut.
    """
    a, k = n0.shape
    assert k == 2

    def req(n, alive, floor, weekend=False):
        book = {m: n[:, i] * alive[:, i] for i, m in enumerate(members)}
        if rule == "bands":
            if weekend:
                return sum(model.staircase(specs[m].bands, book[m], specs[m].weekend) for m in members if specs[m].weekend > 0)
            return model.per_position(specs, book, floor)
        return model.requirement(specs, params, book, floor, weekend)

    full = np.ones((a, k))
    e0 = req(n0, full, tier_floor)
    gross0 = np.abs(n0).sum(axis=1)
    cum = np.zeros((a, k))
    alive = np.ones((a, k))
    cash = np.zeros(a)
    missed = np.zeros(a)
    closed_out = np.zeros(a, bool)
    for t in range(1, WEEK + 1):
        idx = start + t
        r = w.ret[idx].copy()
        if t <= shut_hours:
            missed += r[:, 1]
            r[:, 1] = 0.0
        elif t == shut_hours + 1:
            r[:, 1] += missed
        cum += r
        n = n0 * np.exp(cum)
        unreal = ((n - n0) * alive).sum(axis=1)
        eq = e0 + cash + unreal
        shut = t <= shut_hours
        anyalive = alive.sum(axis=1) > 0
        check = anyalive & w.all_open[idx] if not shut else anyalive & w.open[idx, 0]
        thr = level * req(n, alive, 0.0)
        gs = w.gap_start[idx]
        thr = np.where(gs & ~shut, np.maximum(thr, req(n, alive, 0.0, weekend=True)), thr)
        hit = check & (eq < thr)
        if hit.any():
            for i, m in enumerate(members):
                if shut and i == 1:
                    continue
                sel = hit & (alive[:, i] > 0)
                if sel.any():
                    leg = (n[sel, i] - n0[sel, i]) - model.spread_cost(specs[m], n[sel, i])
                    cash[sel] += (n[sel, i] - n0[sel, i]) - model.spread_cost(specs[m], n[sel, i]) - FEE * np.maximum(leg, 0.0)
                    alive[sel, i] = 0
                    closed_out |= sel
    if shut_hours >= WEEK:  # the shut leg's moves arrive when the week ends
        cum[:, 1] += missed
    n = n0 * np.exp(cum)
    for i, m in enumerate(members):
        sel = alive[:, i] > 0
        leg = (n[sel, i] - n0[sel, i]) - model.spread_cost(specs[m], n[sel, i])
        cash[sel] += leg - FEE * np.maximum(leg, 0.0)
    final = e0 + cash
    return {"e0": e0, "gross": gross0, "closed_out": closed_out, "past_balance": np.maximum(-final, 0.0), "house": -(np.maximum(final, 0.0) - e0)}

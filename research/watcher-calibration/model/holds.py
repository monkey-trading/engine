"""Bonds against griefing: what holding withdrawals costs a challenger, and what each hold costs users and the house.

A challenge of an honest checkpoint holds it, and every later checkpoint, until it resolves (#1664), then loses its bond
(#1675). Under #1675's address-free rule each kind's bond doubles after every lost or inconclusive challenge of that
kind, protocol-wide, and halves back after 30 days without one; an inconclusive price vote forfeits a share of its bond.
A griefer buys the longest hold its budget allows across the kinds. Its spend is set against what each hold costs: the
withdrawals that wait (at a time value) and the flow the house loses while they do. The search over how many challenges
of each kind a budget buys is exact with no halving (`bought_hold`); a second, with halvings, finds a hold that can be
longer (`halving_hold`).

Each hold's length, for an honest checkpoint:
- availability: the operator publishes the challenged range at once, in as many transactions as its bytes take, so
  the hold is the node's reaction and those transactions' inclusion; the deadline bounds it if the operator is slow;
- price: the vote's commit and reveal windows run in full whatever the outcome;
- replay: the griefer takes every one of its own bisection moves to the deadline while an honest defender answers
  each of its moves at once, then the last step's proof.
"""

import math

import numpy as np
from dataclasses import dataclass

HOUR_S = 3600
DAY_S = 86400


@dataclass(frozen=True)
class Kind:
    name: str
    bond: float
    hold_s: float
    forfeit_inconclusive: float = 0.2


def availability_hold_s(range_bytes: float, tx_bytes: float = 94_884, react_s: float = 30, per_tx_s: float = 2.0,
                        deadline_s: float = 2 * HOUR_S) -> float:
    """The node publishes the range in sequential transactions of at most `tx_bytes` of data."""
    return min(react_s + math.ceil(range_bytes / tx_bytes) * per_tx_s, deadline_s)


def replay_hold_s(interval_commands: float, move_s: float = 30 * 60, defender_s: float = 120,
                  proof_s: float = 6 * HOUR_S) -> float:
    """Bisection to one command: two moves per halving, the griefer's at the deadline, the defender's at once."""
    halvings = math.ceil(math.log2(max(interval_commands, 2)))
    return halvings * (move_s + defender_s) + proof_s


def vote_hold_s(commit_s: float = 12 * HOUR_S, reveal_s: float = 12 * HOUR_S) -> float:
    return commit_s + reveal_s


def cumulative_costs(kind: Kind, budget: float, inconclusive: bool, max_multiple: float) -> np.ndarray:
    """What the first `n` successive lost (or, for price, inconclusive) challenges of a kind cost, for every `n`
    the budget reaches, its bond doubling after each to at most `max_multiple` times its base."""
    if kind.bond <= 0:
        raise ValueError("a bond of zero buys unbounded holds")
    lost = kind.forfeit_inconclusive if (inconclusive and kind.name == "price") else 1.0
    costs, total, multiple = [0.0], 0.0, 1.0
    while total + kind.bond * multiple * lost <= budget:
        total += kind.bond * multiple * lost
        costs.append(total)
        multiple = min(multiple * 2, max_multiple)
    return np.array(costs)


def bought_hold(kinds: list[Kind], budget: float, inconclusive: bool = False, max_multiple: float = math.inf):
    """The longest hold a griefer buys with `budget` across three kinds, each kind's bond doubling after each loss
    (to at most `max_multiple` times its base): every count of the first two kinds tried, the third taking what
    the rest of the budget pays for. With `inconclusive`, a price challenge ends inconclusive, naming a quote whose
    reference window holds no trade, and forfeits only its share. Ties go to the smaller spend.

    Returns (seconds held, spent, challenges per kind)."""
    a, b, c = kinds
    ca, cb, cc = (cumulative_costs(k, budget, inconclusive, max_multiple) for k in kinds)
    best = (-1.0, 0.0, None)
    for na, cost_a in enumerate(ca):
        left = budget - cost_a - cb  # for every count of the second kind
        ok = left >= 0
        nc = np.searchsorted(cc, left[ok], side="right") - 1
        nb = np.nonzero(ok)[0]
        held = na * a.hold_s + nb * b.hold_s + nc * c.hold_s
        spent = cost_a + cb[nb] + cc[nc]
        i = int(np.lexsort((spent, -held))[0])
        if (held[i], -spent[i]) > (best[0], -best[1]):
            best = (float(held[i]), float(spent[i]), {a.name: na, b.name: int(nb[i]), c.name: int(nc[i])})
    return best


def halving_hold(kinds: list[Kind], budget: float, inconclusive: bool = False, max_multiple: float = math.inf,
                 quiet_s: float = 30 * DAY_S) -> tuple[float, float, dict]:
    """A hold a griefer buys when each kind's bond also halves, to its base at least, after every `quiet_s` without a
    loss of that kind, as the rule has it: challenges back to back, each the one costing least an hour of hold at the
    bonds then in force. A kind left alone for a month comes back cheaper, which `bought_hold`'s search over counts
    leaves out; this finds a hold, not the longest.

    Returns (seconds held, spent, challenges per kind)."""
    held, spent = 0.0, 0.0
    counts = {k.name: 0 for k in kinds}
    state = {k.name: (1.0, 0.0) for k in kinds}  # each kind's multiple and when it was last set
    while True:
        best = None
        for k in kinds:
            multiple, since = state[k.name]
            while multiple > 1 and held - since >= quiet_s:
                multiple, since = multiple / 2, since + quiet_s
            lost = k.forfeit_inconclusive if (inconclusive and k.name == "price") else 1.0
            cost = k.bond * multiple * lost
            if spent + cost <= budget and (best is None or cost / k.hold_s < best[0]):
                best = (cost / k.hold_s, k, multiple, cost)
        if best is None:
            return held, spent, counts
        _, k, multiple, cost = best
        spent += cost
        held += k.hold_s
        counts[k.name] += 1
        state[k.name] = (min(multiple * 2, max_multiple), held)


def lost_share(kind: Kind) -> float:
    """The cheapest share of its bond a challenge of `kind` can lose: a price challenge that ends inconclusive
    forfeits only its share, and still doubles the bond."""
    return min(kind.forfeit_inconclusive, 1.0) if kind.name == "price" else 1.0


def sustained_hold_per_year(kind: Kind, quiet_days: float = 30) -> tuple[float, float]:
    """A patient griefer that waits out each halving: one challenge at the base bond every `quiet_days`, a price
    challenge ending inconclusive.

    Returns (seconds held a year, spend a year)."""
    per_year = 365 / quiet_days
    return per_year * kind.hold_s, per_year * kind.bond * lost_share(kind)


def hold_cost(hold_s: float, withdrawals_per_day: float, distributions_per_day: float, flow_loss: float,
              time_value_per_year: float) -> dict:
    """What one hold of `hold_s` costs: each dollar withdrawn during it waits on average half the hold (the
    withdrawals before it pay against an older checkpoint), and the house loses `flow_loss` of its distributions
    while it lasts."""
    waiting = withdrawals_per_day * hold_s / DAY_S
    users = waiting * (hold_s / 2) / (365 * DAY_S) * time_value_per_year
    house = distributions_per_day * flow_loss * hold_s / DAY_S
    return {"withdrawals_held": waiting, "users": users, "house": house, "total": users + house}


def inflation_cost(kind: Kind, target_multiple: float) -> float:
    """What raising a kind's bond to `target_multiple` times its base costs, in lost challenges, or for price
    inconclusive ones, before an attack."""
    steps = math.ceil(math.log2(max(target_multiple, 1)))
    return kind.bond * (2**steps - 1) * lost_share(kind)

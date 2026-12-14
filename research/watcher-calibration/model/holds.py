"""Bonds against griefing: what holding withdrawals costs a challenger, and what each hold costs users and the house.

A challenge of an honest checkpoint holds it, and every later checkpoint, until it resolves (#1664), then loses its
bond (#1675). Under #1675's address-free rule each kind's bond doubles after every lost or inconclusive challenge of
that kind, protocol-wide, and halves back after 30 days without one; an inconclusive price vote forfeits a share of
its bond. A griefer buys hold time kind by kind, cheapest hour first. Its spend is set against what each hold costs:
the withdrawals that wait (at a time value) and the flow the house loses while they do.

Each hold's length, for an honest checkpoint:
- availability: the operator publishes the challenged range at once, in as many transactions as its bytes take, so
  the hold is the node's reaction and those transactions' inclusion; the deadline bounds it if the operator is slow;
- price: the vote's commit and reveal windows run in full whatever the outcome;
- replay: the griefer takes every one of its own bisection moves to the deadline while an honest defender answers
  each of its moves at once, then the last step's proof.
"""

import math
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


def bought_hold(kinds: list[Kind], budget: float, inconclusive: bool = False, max_multiple: float = math.inf):
    """The longest hold a griefer buys with `budget`, taking the cheapest hold-hour next across kinds, each kind's
    bond doubling after each loss (to at most `max_multiple` times its base). With `inconclusive`, a price
    challenge ends with no quorum and forfeits only its share.

    Returns (seconds held, spent, challenges per kind)."""
    multiple = {k.name: 1.0 for k in kinds}
    count = dict.fromkeys(multiple, 0)
    held = spent = 0.0
    while True:
        def cost(k):
            lost = k.forfeit_inconclusive if (inconclusive and k.name == "price") else 1.0
            return k.bond * multiple[k.name] * lost

        best = min(kinds, key=lambda k: cost(k) / k.hold_s)
        if spent + cost(best) > budget:
            return held, spent, count
        spent += cost(best)
        held += best.hold_s
        count[best.name] += 1
        multiple[best.name] = min(multiple[best.name] * 2, max_multiple)


def sustained_hold_per_year(kind: Kind, quiet_days: float = 30) -> tuple[float, float]:
    """A patient griefer that waits out each halving: one challenge at the base bond every `quiet_days`.

    Returns (seconds held a year, spend a year)."""
    per_year = 365 / quiet_days
    return per_year * kind.hold_s, per_year * kind.bond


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
    """What raising a kind's bond to `target_multiple` times its base costs, in lost challenges, before an attack."""
    steps = math.ceil(math.log2(max(target_multiple, 1)))
    return kind.bond * (2**steps - 1)

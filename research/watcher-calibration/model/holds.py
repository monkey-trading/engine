"""Bonds against griefing, with the cost of a hold to the challenger, to users and to the house.

A challenge of an honest checkpoint holds that checkpoint, and every later one, until the challenge resolves. The
challenger then loses its bond. A bond does not depend on who challenges. Each kind's bond doubles after every lost
or inconclusive challenge of that kind, across the whole protocol. The bond halves back after 30 days without one.
An inconclusive price vote forfeits only a share of its bond.

A griefer buys the longest hold that its budget allows across the three kinds. This module sets the griefer's
spend against what each hold costs. A hold costs the users the time value of the withdrawals that wait, and it
costs the house the flow it loses while they wait.

Two searches find the hold that a budget buys. `bought_hold` is exact when bonds never halve, because it tries
every count of the first two kinds. `halving_hold` lets bonds halve and finds a hold that can be longer. It is
greedy, so the hold it finds is not necessarily the longest.

The length of a hold, for an honest checkpoint, depends on the kind of challenge.
- Availability: the operator publishes the challenged range at once, in as many transactions as its bytes take.
  The hold is the node's reaction time plus the inclusion of those transactions.
  The deadline limits the hold if the operator is slow.
- Price: the vote's commit and reveal windows run in full, whatever the outcome.
- Replay: the griefer takes every one of its own bisection moves to the deadline.
  An honest defender answers each move at once.
  The hold ends with the proof of the last step.

This module does not decide the bonds. `run.py` chooses them and calls these functions.
"""

import math

import numpy as np
from dataclasses import dataclass

HOUR_S = 3600
DAY_S = 86400


@dataclass(frozen=True)
class Kind:
    """One kind of challenge.

    It has a base bond, the length of the hold it causes, and the share of the bond that an inconclusive one
    forfeits.

    `forfeit_inconclusive` is the share of the bond that an inconclusive challenge forfeits. It applies to the
    `price` kind only.
    """

    name: str
    bond: float
    hold_s: float
    forfeit_inconclusive: float = 0.2


def availability_hold_s(range_bytes: float, tx_bytes: float = 94_884, react_s: float = 30, per_tx_s: float = 2.0,
                        deadline_s: float = 2 * HOUR_S) -> float:
    """Returns the seconds that a challenge of an availability range holds a checkpoint.

    The node reacts after `react_s`, then publishes the range in sequential transactions of at most `tx_bytes`
    bytes of data. Each transaction takes `per_tx_s` seconds to be included. The result is at most `deadline_s`.
    """
    return min(react_s + math.ceil(range_bytes / tx_bytes) * per_tx_s, deadline_s)


def replay_hold_s(interval_commands: float, move_s: float = 30 * 60, defender_s: float = 120,
                  proof_s: float = 6 * HOUR_S) -> float:
    """Returns the seconds that a replay challenge holds a checkpoint.

    The challenge bisects the interval to one command. Each halving takes two moves. The griefer's move takes
    `move_s`, which is the deadline, and the defender's move takes `defender_s`. The proof of the last step then
    takes `proof_s`.
    """
    halvings = math.ceil(math.log2(max(interval_commands, 2)))
    return halvings * (move_s + defender_s) + proof_s


def vote_hold_s(commit_s: float = 12 * HOUR_S, reveal_s: float = 12 * HOUR_S) -> float:
    """Returns the seconds that a price challenge holds a checkpoint.

    The hold is the commit window plus the reveal window.
    """
    return commit_s + reveal_s


def cumulative_costs(kind: Kind, budget: float, inconclusive: bool, max_multiple: float) -> np.ndarray:
    """Returns the cumulative cost of the first `n` successive lost challenges of a kind, for each `n`.

    The array starts at zero and ends at the last `n` that the budget pays for. The function raises `ValueError`
    when the kind's bond is not positive, because a bond of zero buys unbounded holds. For the price kind with
    `inconclusive` set, each challenge ends inconclusive and costs only its forfeited share. The bond doubles after
    each challenge, up to `max_multiple` times its base.
    """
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
    """Returns the longest hold that a griefer buys with `budget` across three kinds of challenge.

    Each kind's bond doubles after each loss, up to `max_multiple` times its base. The search tries every count of
    the first two kinds. The third kind takes as many challenges as the rest of the budget pays for. With
    `inconclusive`, every price challenge ends inconclusive. Such a challenge names a quote whose reference window
    has no trade, and it forfeits only its share. Ties go to the smaller spend.

    Returns (seconds held, amount spent, challenges per kind).
    """
    a, b, c = kinds
    ca, cb, cc = (cumulative_costs(k, budget, inconclusive, max_multiple) for k in kinds)
    best = (-1.0, 0.0, None)
    for na, cost_a in enumerate(ca):
        left = budget - cost_a - cb  # The budget left, for every count of the second kind.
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
    """Returns a hold that a griefer buys when each kind's bond also halves.

    A bond halves after every `quiet_s` seconds without a loss of that kind, while it is above its base. With a
    `max_multiple` that is not a power of two, a halving can take it below its base. The
    griefer sends challenges back to back. Each challenge is the one with the lowest cost for each second of hold,
    at the bonds that apply then. A kind left alone for a month becomes cheaper again. The search in `bought_hold`
    leaves that out. This function is greedy, so it finds a hold that is not necessarily the longest.

    Returns (seconds held, amount spent, challenges per kind).
    """
    held, spent = 0.0, 0.0
    counts = {k.name: 0 for k in kinds}
    state = {k.name: (1.0, 0.0) for k in kinds}  # Each kind's bond multiple, and the time it was last set.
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
    """Returns the smallest share of its bond that a challenge of `kind` can lose.

    A price challenge that ends inconclusive forfeits only its share, and the bond still doubles.
    """
    return min(kind.forfeit_inconclusive, 1.0) if kind.name == "price" else 1.0


def sustained_hold_per_year(kind: Kind, quiet_days: float = 30) -> tuple[float, float]:
    """Returns the hold and spend for one year of a patient griefer.

    The griefer waits out each halving, so it sends one challenge at the base bond every `quiet_days` days. A
    price challenge ends inconclusive.

    Returns (seconds held in a year, amount spent in a year).
    """
    per_year = 365 / quiet_days
    return per_year * kind.hold_s, per_year * kind.bond * lost_share(kind)


def hold_cost(hold_s: float, withdrawals_per_day: float, distributions_per_day: float, flow_loss: float,
              time_value_per_year: float) -> dict:
    """Returns what one hold of `hold_s` seconds costs, as a dictionary of dollar figures.

    The withdrawals during the hold wait. Each dollar withdrawn waits on average half the hold, and the users'
    cost is that wait at `time_value_per_year`. The house loses `flow_loss` of its distributions while the hold
    lasts. The dictionary has the dollars that wait (`withdrawals_held`), the users' cost, the house's cost and
    their total.
    """
    waiting = withdrawals_per_day * hold_s / DAY_S
    users = waiting * (hold_s / 2) / (365 * DAY_S) * time_value_per_year
    house = distributions_per_day * flow_loss * hold_s / DAY_S
    return {"withdrawals_held": waiting, "users": users, "house": house, "total": users + house}


def inflation_cost(kind: Kind, target_multiple: float) -> float:
    """Returns what raising a kind's bond to `target_multiple` times its base costs before an attack.

    The cost is that of the lost challenges that double the bond. The number of doublings is rounded up, so the
    bond reaches the next power of two at or above `target_multiple`, and the cap `max_multiple` is ignored. For the
    price kind, the challenges end inconclusive.
    """
    steps = math.ceil(math.log2(max(target_multiple, 1)))
    return kind.bond * (2**steps - 1) * lost_share(kind)

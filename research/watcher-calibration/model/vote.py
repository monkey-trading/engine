"""The staker vote's security: what corrupting the stake that votes costs, against what a corrupted vote takes.

A price challenge holds its checkpoint until a commit-reveal vote of `Staking` stake resolves it (#1664 §4, #1677):
the challenge succeeds with more than `majority` of the revealed weight, provided the revealed weight reaches
`quorum` of all stake; a vote without quorum ends the hold. An attacker keeping a false checkpoint therefore wins in
either of two ways: honest turnout stays below the quorum, or its weight blocks the majority, which takes more than
`1 - majority` of the revealed weight. Once the hold ends the checkpoint is past a day old, so the take is every
dollar the vault holds (#1668). An attacker striking an honest checkpoint needs more than `majority` of the revealed
weight, and its take is the holds and the rollback the strike causes.

Weight is stake at the block before the challenge opens, as decided, so it is bought or bribed beforehand. Bought
stake is new stake, accumulated from MONKEY not staked over the weeks before the attack: it costs its price impact,
linear in the dollars bought against a depth (the dollars of buying that would double the price), and, locked through
the 28-day cooldown, the share of its value MONKEY loses once the theft is public. The attacker takes the cheapest
mix of bought stake and bribes that outweighs the honest weight, the owner's included. A bribed staker needs at least its own expected loss: the slash if the attacker's side
loses, and, if it internalises it, the fall in its own stake's value. A bribed voter who would have voted honestly
counts twice, since its vote leaves the honest side.
"""

import math
from dataclasses import dataclass


@dataclass(frozen=True)
class Electorate:
    staked_value: float  # dollars of MONKEY staked
    owner_share: float  # the owner's share of stake, which always votes honestly
    other_turnout: float  # the share of the remaining stake that votes honestly within the windows
    depth: float  # the dollars of buying, over the weeks an attacker accumulates, that would double MONKEY's price

    @property
    def honest_turnout(self) -> float:
        return self.owner_share + (1 - self.owner_share) * self.other_turnout


@dataclass(frozen=True)
class Rules:
    quorum: float = 0.20
    majority: float = 0.5
    slash: float = 0.10


def weight_to_block(e: Electorate, r: Rules) -> float:
    """The share of all stake an attacker needs to keep a false checkpoint, 0 when honest turnout misses quorum."""
    h = e.honest_turnout
    if h < r.quorum:
        return 0.0
    # The challenge needs more than `majority` of revealed weight: block it with more than (1 - m) / m of h.
    return h * (1 - r.majority) / r.majority


def weight_to_strike(e: Electorate, r: Rules) -> float:
    """The share an attacker needs to strike an honest checkpoint: more than `majority` of the revealed weight."""
    h = e.honest_turnout
    need = h * r.majority / (1 - r.majority)
    # Bought stake `b` reaches quorum once h + b is the quorum's share of the stake it enlarges, 1 + b.
    return max(need, (r.quorum - h) / (1 - r.quorum), 0.0)


def buy_cost(share: float, e: Electorate, crash: float) -> float:
    """Buying new stake worth `share` of the staked value: the price impact's premium, linear in the dollars bought
    (the average price rises by half the final rise, `dollars / depth`), plus the locked stake's fall by `crash`."""
    dollars = share * e.staked_value
    if dollars <= 0:
        return 0.0
    return dollars * dollars / (2 * e.depth) + dollars * crash


def bribe_weights(e: Electorate, r: Rules, attack: str = "keep", bought: float = 0.0) -> tuple[float, float]:
    """The shares of all stake an attacker bribes to win beside `bought` new stake, as (switched, recruited):
    switching a voter who would vote honestly takes a vote from the honest side and gives it to the attacker,
    recruiting stake that would not vote only gives one. The owner's stake is never bribed. Switching goes first,
    since it counts twice.

    Returns (inf, inf) when the bribable stake cannot win beside what was bought."""
    h = e.honest_turnout
    participating = h - e.owner_share
    inactive = 1 - h
    if attack == "keep" and h < r.quorum:
        return 0.0, 0.0
    k = (1 - r.majority) / r.majority if attack == "keep" else r.majority / (1 - r.majority)
    # Winning needs the attacker's weight past k times the honest weight left: bought + x + y > k (h - x).
    switched = min(participating, max(k * h - bought, 0.0) / (1 + k))
    recruited = max(k * (h - switched) - switched - bought, 0.0)
    if attack == "strike":
        # Switching leaves the revealed weight as it was, so only recruited or bought stake brings it to quorum, and
        # bought stake adds to the stake the quorum is a share of.
        recruited = max(recruited, r.quorum * (1 + bought) - h - bought)
    if recruited > inactive:
        return math.inf, math.inf
    return switched, recruited


def bribe_cost(e: Electorate, r: Rules, crash: float, internalised: bool, lose_probability: float,
               attack: str = "keep", bought: float = 0.0) -> float:
    """Bribing the weight `bribe_weights` needs beside `bought` new stake, each bribed dollar of stake paid its
    expected loss: the slash if the attacker's side loses, and, if it internalises it, the fall in its own stake's
    value."""
    switched, recruited = bribe_weights(e, r, attack, bought)
    per_dollar = r.slash * lose_probability + (crash if internalised else 0.0)
    return (switched + recruited) * e.staked_value * per_dollar


def abstention_cost(e: Electorate, r: Rules, crash: float, internalised: bool) -> float:
    """Keeping a false checkpoint by paying participating stakers, other than the owner, not to reveal, until the
    honest turnout misses the quorum and the vote ends without a verdict. An abstaining staker risks no slash, so it
    needs only the fall in its own stake's value, if it counts it. Infinite when the owner's share alone reaches the
    quorum."""
    h = e.honest_turnout
    needed = h - r.quorum
    if needed <= 0:
        return 0.0
    if needed >= h - e.owner_share:
        return math.inf
    return needed * e.staked_value * (crash if internalised else 0.0)


def corruption_cost(share: float, e: Electorate, r: Rules, crash: float, internalised: bool,
                    lose_probability: float = 0.1, attack: str = "keep") -> float:
    """The cheapest mix of new stake and bribes that wins, `share` being the new stake that wins alone. Bribes fall
    linearly as stake is bought, a recruit for each unit bought until none is left, then a switched voter for each
    1 + k units, while buying costs convexly, so the cheapest mix lies at a segment's end or at a stationary point
    of the buying cost against the bribes it saves; each is tried, with a grid as a check."""
    h = e.honest_turnout
    k = (1 - r.majority) / r.majority if attack == "keep" else r.majority / (1 - r.majority)
    per_dollar = r.slash * lose_probability + (crash if internalised else 0.0)
    participating, inactive = h - e.owner_share, 1 - h
    recruit_end = max(k * h - (1 + k) * participating, 0.0)
    feasible = max(recruit_end - inactive, 0.0)
    scale = e.depth / e.staked_value
    candidates = {0.0, share, feasible, recruit_end, min(k * h, share)}
    for saved in (per_dollar, per_dollar / (1 + k)):
        candidates.add(max(saved - crash, 0.0) * scale)
    candidates.update(share * i / 40 for i in range(41))

    def cost(bought):
        return buy_cost(bought, e, crash) + bribe_cost(e, r, crash, internalised, lose_probability, attack, bought)

    best = min(cost(min(max(b, 0.0), share)) for b in candidates)
    return min(best, abstention_cost(e, r, crash, internalised)) if attack == "keep" else best


def staked_value_needed(take: float, e: Electorate, r: Rules, crash: float, internalised: bool,
                        lose_probability: float = 0.1, attack: str = "keep") -> float:
    """The least staked value at which corrupting the vote costs more than `take`, the depth scaling with it (a fixed
    share of the staked value), by bisection; infinite when no staked value suffices."""
    ratio = e.depth / e.staked_value

    def cost(value):
        scaled = Electorate(value, e.owner_share, e.other_turnout, value * ratio)
        share = weight_to_block(scaled, r) if attack == "keep" else weight_to_strike(scaled, r)
        return corruption_cost(share, scaled, r, crash, internalised, lose_probability, attack)

    lo, hi = 1.0, 1e13
    if cost(hi) <= take:
        return float("inf")
    for _ in range(200):
        mid = (lo * hi) ** 0.5
        if cost(mid) > take:
            hi = mid
        else:
            lo = mid
    return hi

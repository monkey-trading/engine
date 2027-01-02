"""The security of the staker vote, as the cost of corrupting the stake that votes against what a corrupted vote takes.

A price challenge holds its checkpoint until a commit-reveal vote of `Staking` stake resolves it. The challenge
succeeds when more than `majority` of the revealed weight votes for it, provided the revealed weight reaches
`quorum` of all stake. A vote without quorum ends the hold.

An attacker that keeps a false checkpoint therefore wins in either of two ways. Honest turnout can stay below the
quorum. Or the attacker's weight can block the majority, which takes more than `1 - majority` of the revealed
weight. Once the hold ends, the checkpoint is more than a day old, so the take is every dollar that the vault
holds. An attacker that strikes an honest checkpoint needs more than `majority` of the revealed weight. Its take is
the holds and the rollback that the strike causes.

Weight is the stake at the block before the challenge opens, so the attacker buys or bribes it beforehand. Bought
stake is new stake, accumulated from MONKEY that was not staked over the weeks before the attack. It costs its
price impact, which is linear in the dollars bought, measured against a depth. The depth is the dollars of buying
that would double the price. Bought stake also costs the share of its value that MONKEY loses once the theft is
public, because the stake is locked through the 28-day cooldown.

The attacker takes the cheapest mix of bought stake and bribes that outweighs the honest weight, including the
owner's. A bribed staker needs at least its own expected loss. That loss is the slash, if the attacker's side
loses. If the staker internalises the fall in MONKEY's price, the loss also includes the fall in the value of its
own stake. A bribed voter who would have voted honestly counts twice, because the vote leaves the honest side.

This module does not choose the quorum, majority, slash or electorates to study. `run.py` passes them in.
"""

import math
from dataclasses import dataclass


@dataclass(frozen=True)
class Electorate:
    """The stakers who vote, with the market depth that an attacker faces when it buys stake."""

    staked_value: float  # Dollars of MONKEY staked.
    owner_share: float  # The owner's share of stake. The owner always votes honestly.
    other_turnout: float  # The share of the remaining stake that votes honestly within the windows.
    depth: float  # The dollars of buying, over the weeks an attacker accumulates, that would double MONKEY's price.

    @property
    def honest_turnout(self) -> float:
        """Returns the share of all stake that votes honestly.

        It is the owner's share plus the turnout of the rest of the stake.
        """
        return self.owner_share + (1 - self.owner_share) * self.other_turnout


@dataclass(frozen=True)
class Rules:
    """The vote's rules.

    The quorum is a share of all stake. The majority is a share of the revealed weight. The slash is a share of a
    voter's stake.
    """

    quorum: float = 0.20
    majority: float = 0.5
    slash: float = 0.10


def weight_to_block(e: Electorate, r: Rules) -> float:
    """Returns the share of all stake that an attacker needs to keep a false checkpoint.

    The result is 0 when honest turnout misses the quorum, because the vote then ends without a verdict.
    """
    h = e.honest_turnout
    if h < r.quorum:
        return 0.0
    # The challenge needs more than `majority` of the revealed weight. The attacker blocks it with more than
    # (1 - majority) / majority times the honest weight h.
    return h * (1 - r.majority) / r.majority


def weight_to_strike(e: Electorate, r: Rules) -> float:
    """Returns the share of all stake that an attacker needs to strike an honest checkpoint.

    The attacker needs more than `majority` of the revealed weight, and the revealed weight must reach the quorum.
    """
    h = e.honest_turnout
    need = h * r.majority / (1 - r.majority)
    # Bought stake `b` reaches the quorum once h + b is the quorum's share of 1 + b, which is the stake after the
    # purchase.
    return max(need, (r.quorum - h) / (1 - r.quorum), 0.0)


def buy_cost(share: float, e: Electorate, crash: float) -> float:
    """Returns the cost of buying new stake worth `share` of the staked value.

    The cost has two parts. The first is the price impact's premium. The impact is linear in the dollars bought, so
    the average price rises by half the final rise, and the final rise is `dollars / depth`. The second is the fall
    in the value of the locked stake, by the share `crash`.
    """
    dollars = share * e.staked_value
    if dollars <= 0:
        return 0.0
    return dollars * dollars / (2 * e.depth) + dollars * crash


def bribe_weights(e: Electorate, r: Rules, attack: str = "keep", bought: float = 0.0) -> tuple[float, float]:
    """Returns the shares of all stake that an attacker bribes to win beside `bought` new stake.

    The result is (switched, recruited). Switching a voter who would vote honestly takes a vote from the honest
    side and gives it to the attacker. Recruiting stake that would not vote only gives the attacker a vote. The
    owner's stake is never bribed. Switching goes first, because it counts twice.

    The result is (0, 0) when the attack keeps a false checkpoint and honest turnout already misses the quorum. It is
    (inf, inf) when the bribable stake cannot win beside what was bought.
    """
    h = e.honest_turnout
    participating = h - e.owner_share
    inactive = 1 - h
    if attack == "keep" and h < r.quorum:
        return 0.0, 0.0
    k = (1 - r.majority) / r.majority if attack == "keep" else r.majority / (1 - r.majority)
    # Winning needs the attacker's weight to pass k times the honest weight that is left. With x switched and y
    # recruited, that is bought + x + y > k (h - x).
    switched = min(participating, max(k * h - bought, 0.0) / (1 + k))
    recruited = max(k * (h - switched) - switched - bought, 0.0)
    if attack == "strike":
        # Switching leaves the revealed weight as it was, so only recruited or bought stake brings it to the quorum.
        # Bought stake also adds to the total stake, of which the quorum is a share.
        recruited = max(recruited, r.quorum * (1 + bought) - h - bought)
    if recruited > inactive:
        return math.inf, math.inf
    return switched, recruited


def bribe_cost(e: Electorate, r: Rules, crash: float, internalised: bool, lose_probability: float,
               attack: str = "keep", bought: float = 0.0) -> float:
    """Returns the cost of bribing the weight that `bribe_weights` needs beside `bought` new stake.

    Each bribed dollar of stake is paid its expected loss. That loss is the slash times `lose_probability`, the
    chance that the attacker's side loses. If the staker internalises the fall in price, the loss also includes the
    fall in the value of its own stake. The argument `attack` is `keep` or `strike`.
    """
    switched, recruited = bribe_weights(e, r, attack, bought)
    per_dollar = r.slash * lose_probability + (crash if internalised else 0.0)
    return (switched + recruited) * e.staked_value * per_dollar


def abstention_cost(e: Electorate, r: Rules, crash: float, internalised: bool) -> float:
    """Returns the cost of keeping a false checkpoint by paying stakers not to reveal.

    The attacker pays participating stakers, other than the owner, until honest turnout misses the quorum and the
    vote ends without a verdict. An abstaining staker risks no slash, so it needs only the fall in its own stake's
    value, if it counts that. The result is 0 when honest turnout already misses the quorum. It is infinite when
    the owner's share alone reaches the quorum.
    """
    h = e.honest_turnout
    needed = h - r.quorum
    if needed <= 0:
        return 0.0
    if needed >= h - e.owner_share:
        return math.inf
    return needed * e.staked_value * (crash if internalised else 0.0)


def corruption_cost(share: float, e: Electorate, r: Rules, crash: float, internalised: bool,
                    lose_probability: float = 0.1, attack: str = "keep") -> float:
    """Returns the cost of the cheapest mix of new stake and bribes that wins.

    The argument `share` is the new stake that wins alone. The argument `attack` is `keep` for keeping a false
    checkpoint and `strike` for striking an honest one. The argument `lose_probability` is the chance that the
    attacker's side loses, which sets the expected slash of a bribed staker.

    The bribes that a win needs fall linearly as stake is bought. One recruit is saved for each unit bought until
    no recruit is left. Then one switched voter is saved for each 1 + k units. Here k is the ratio of the
    attacker's weight to the honest weight that it needs.

    Buying costs convexly. The cheapest mix therefore lies at the end of a segment, or at a stationary point of
    the buying cost against the bribes that it saves. The function tries each of these, and a grid of 41 points as
    a check. For an attack that keeps a false checkpoint, the result is at most the cost of abstention.
    """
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
    """Returns the least staked value at which corrupting the vote costs more than `take`.

    The depth scales with the staked value, as a fixed multiple of it. The function finds the value by bisection.
    The arguments `lose_probability` and `attack` are those of `corruption_cost`.
    The result is infinite when no staked value up to 1e13 suffices.
    """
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

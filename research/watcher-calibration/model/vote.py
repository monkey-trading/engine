"""The staker vote's security: what corrupting the stake that votes costs, against what a corrupted vote takes.

A price challenge holds its checkpoint until a commit-reveal vote of `Staking` stake resolves it (#1664 §4, #1677):
the challenge succeeds with more than `majority` of the revealed weight, provided the revealed weight reaches
`quorum` of all stake; a vote without quorum ends the hold. An attacker keeping a false checkpoint therefore wins in
either of two ways: honest turnout stays below the quorum, or its weight blocks the majority, which takes more than
`1 - majority` of the revealed weight. Once the hold ends the checkpoint is past a day old, so the take is every
dollar the vault holds (#1668). An attacker striking an honest checkpoint needs more than `majority` of the revealed
weight, and its take is the holds and the rollback the strike causes.

Weight is stake at the block before the challenge opens (#1677, decided), so it is bought or bribed beforehand.
Bought stake costs its price impact on a constant-product pool and, locked through the 28-day cooldown, the share
of its value MONKEY loses once the theft is public. A bribed staker needs at least its own expected loss: the slash
if the attacker's side loses, and, if it internalises it, the fall in its own stake's value.
"""

from dataclasses import dataclass


@dataclass(frozen=True)
class Electorate:
    staked_value: float  # dollars of MONKEY staked
    owner_share: float  # the owner's share of stake, which always votes honestly
    other_turnout: float  # the share of the remaining stake that votes honestly within the windows
    pool_liquidity: float  # dollars on each side of MONKEY's main constant-product pool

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
    return max(need, r.quorum - h, 0.0)


def buy_cost(share: float, e: Electorate, crash: float) -> float:
    """Buying `share` of the staked value through the pool, holding it through the cooldown while MONKEY falls by
    `crash`: the pool's premium over the price, plus the locked stake's fall. Infinite when the pool cannot supply it."""
    dollars = share * e.staked_value
    if dollars <= 0:
        return 0.0
    if dollars >= e.pool_liquidity:
        return float("inf")
    paid = e.pool_liquidity * dollars / (e.pool_liquidity - dollars)
    return (paid - dollars) + dollars * crash


def bribe_cost(share: float, e: Electorate, r: Rules, crash: float, internalised: bool, lose_probability: float) -> float:
    """Bribing `share` of the staked value from the stake that does not vote honestly. Infinite when that stake is
    too small."""
    available = 1 - e.honest_turnout
    if share > available:
        return float("inf")
    per_dollar = r.slash * lose_probability + (crash if internalised else 0.0)
    return share * e.staked_value * per_dollar


def corruption_cost(share: float, e: Electorate, r: Rules, crash: float, internalised: bool,
                    lose_probability: float = 0.1) -> float:
    return min(buy_cost(share, e, crash), bribe_cost(share, e, r, crash, internalised, lose_probability))


def staked_value_needed(take: float, e: Electorate, r: Rules, crash: float, internalised: bool,
                        lose_probability: float = 0.1, attack: str = "keep") -> float:
    """The least staked value at which corrupting the vote costs more than `take`, the pool scaling with it (its
    liquidity a fixed share of the staked value), by bisection; infinite when no staked value suffices, and zero when
    any does, because the weight needed is more than the pool and the stake outside the honest vote can supply."""
    ratio = e.pool_liquidity / e.staked_value

    def cost(value):
        scaled = Electorate(value, e.owner_share, e.other_turnout, value * ratio)
        share = weight_to_block(scaled, r) if attack == "keep" else weight_to_strike(scaled, r)
        return corruption_cost(share, scaled, r, crash, internalised, lose_probability)

    lo, hi = 1.0, 1e13
    if cost(hi) <= take:
        return float("inf")
    if cost(lo) > take:
        return 0.0  # corruption costs more than the take at any staked value: the stake it needs is not for sale
    for _ in range(200):
        mid = (lo * hi) ** 0.5
        if cost(mid) > take:
            hi = mid
        else:
            lo = mid
    return hi

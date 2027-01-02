"""A watcher's yearly costs and break-even reward when rewards come only from collateral slashed in a dispute it wins.

A watcher's expected reward for a year is the product of three numbers. The first is the rate of provable
faults. The second is the watcher's chance of landing first among the watchers racing it. The third is what a win
pays. A win pays the struck member's slashed self-bond, which is nothing for the first operator because its
registration predates MONKEY. It also pays the defender's bond in a lost replay defence, and the losing bonds and
the voters' slash of a price dispute.

A watcher's costs are a server, chain providers, a market-data plan for each vendor whose quotes it checks, and the
capital that its bonds lock. Watching pays when the reward covers the costs. The self-bond at which it does is the
size that makes independent watching worthwhile.

This module prices the costs and solves for the break-even reward. It does not estimate fault rates or win
probabilities. The callers in `run.py` supply them.
"""

from dataclasses import dataclass


@dataclass(frozen=True)
class Costs:
    """A watcher's running costs for one year, in dollars.

    `bond_capital` is the capital that the watcher's bonds lock, and `capital_rate` is the yearly cost of that
    capital as a fraction.
    """

    server: float
    providers: float
    data: float
    bond_capital: float
    capital_rate: float

    @property
    def per_year(self) -> float:
        """Returns the total yearly cost, including the cost of the capital the bonds lock."""
        return self.server + self.providers + self.data + self.bond_capital * self.capital_rate


# The estimate of a watcher's costs. The estimate has four parts. The first is a server that can replay the log and
# record feeds, at $150 to $300 a month. The second is chain providers, at $50 a month. The third is a market-data
# plan for the non-crypto classes, at about $100 a month for each of Massive, TraderMade and Alpaca. The fourth is
# the capital of the watcher's bonds, with one challenge of each kind open at once at the bonds this study proposes.
# Those bonds are $5,000 for availability, $100,000 for price and $50,000 for replay.
PROPOSED_BOND_CAPITAL = 155_000
CRYPTO_ONLY = Costs(server=12 * 150, providers=12 * 50, data=0, bond_capital=PROPOSED_BOND_CAPITAL, capital_rate=0.05)
EVERY_CLASS = Costs(server=12 * 300, providers=12 * 50, data=12 * 300, bond_capital=PROPOSED_BOND_CAPITAL,
                    capital_rate=0.05)


def able_after_inflation(max_multiple: float) -> Costs:
    """Returns the costs of a watcher of every class that holds the capital to post one challenge of each kind.

    The bonds are `max_multiple` times the proposed bonds, which is the most that an attacker can raise them to
    before it attacks.
    """
    return Costs(server=12 * 300, providers=12 * 50, data=12 * 300, bond_capital=max_multiple * PROPOSED_BOND_CAPITAL,
                 capital_rate=0.05)


def expected_reward(faults_per_year: float, win_probability: float, reward: float) -> float:
    """Returns a watcher's expected reward for one year."""
    return faults_per_year * win_probability * reward


def break_even_reward(costs: Costs, faults_per_year: float, competitors: int) -> float:
    """Returns the reward per fault at which a watcher breaks even.

    The watcher races `competitors - 1` others of equal speed, so each wins one fault in `competitors`. The result
    is infinite when there are no faults.
    """
    if faults_per_year <= 0:
        return float("inf")
    return costs.per_year * competitors / faults_per_year


def break_even_self_bond_monkey(costs: Costs, faults_per_year: float, competitors: int, monkey_price: float,
                                slash_share: float = 1.0) -> float:
    """Returns the self-bond, in MONKEY, whose slash pays a break-even reward.

    `slash_share` is the share of the self-bond that a win pays to the watcher. The result is infinite when
    `monkey_price` is not positive.
    """
    reward = break_even_reward(costs, faults_per_year, competitors)
    return reward / (monkey_price * slash_share) if monkey_price > 0 else float("inf")


def operator_cover(costs: Costs, independent_watchers: int, own: Costs | None = None) -> float:
    """Returns what the operator pays for one year to keep `independent_watchers` running.

    The operator does not control these watchers, and it also runs one watcher itself, at `own`'s costs. By default
    `own` is the same as `costs`. The operator pays the full cost of each watcher, which is the case when watching
    does not pay.
    """
    return (own or costs).per_year + costs.per_year * independent_watchers

"""A watcher's economics when rewards come only from collateral slashed in the dispute it wins (#1674, decided).

A watcher's expected reward a year is the rate of provable faults, times its chance of landing first among the
watchers racing it, times what a win pays: the struck member's slashed self-bond (none for the first operator,
whose registration predates MONKEY), the defender's bond in a lost replay defence, and the losing bonds and
voters' slash of a price dispute. Its costs are a server, chain providers, a market-data plan for each vendor
whose quotes it checks, and the capital its bonds lock. Watching pays when the reward covers the costs; the
self-bond at which it does is the size that makes independent watching worthwhile.
"""

from dataclasses import dataclass


@dataclass(frozen=True)
class Costs:
    """A watcher's running costs a year, in dollars."""

    server: float
    providers: float
    data: float
    bond_capital: float
    capital_rate: float

    @property
    def per_year(self) -> float:
        return self.server + self.providers + self.data + self.bond_capital * self.capital_rate


# The estimate of a watcher's costs the rewards decision gives: a server able to replay and record feeds, $150 to
# $300 a month; chain providers; for the non-crypto classes about $100 a month for each of Massive, TraderMade and
# Alpaca; and its bonds' capital, one challenge of each kind open at once at the bonds this study proposes ($5,000
# availability, $100,000 price, $50,000 replay).
PROPOSED_BOND_CAPITAL = 155_000
CRYPTO_ONLY = Costs(server=12 * 150, providers=12 * 50, data=0, bond_capital=PROPOSED_BOND_CAPITAL, capital_rate=0.05)
EVERY_CLASS = Costs(server=12 * 300, providers=12 * 50, data=12 * 300, bond_capital=PROPOSED_BOND_CAPITAL,
                    capital_rate=0.05)
# A watcher able to challenge after an attacker has raised every kind's bond to the largest multiple, 8 times.
AFTER_INFLATION = Costs(server=12 * 300, providers=12 * 50, data=12 * 300, bond_capital=8 * PROPOSED_BOND_CAPITAL,
                        capital_rate=0.05)


def able_after_inflation(max_multiple: float) -> Costs:
    """A watcher of every class holding the capital to post one challenge of each kind at `max_multiple` times the
    proposed bonds, the most an attacker can raise them to before it attacks."""
    return Costs(server=12 * 300, providers=12 * 50, data=12 * 300, bond_capital=max_multiple * PROPOSED_BOND_CAPITAL,
                 capital_rate=0.05)


def expected_reward(faults_per_year: float, win_probability: float, reward: float) -> float:
    return faults_per_year * win_probability * reward


def break_even_reward(costs: Costs, faults_per_year: float, competitors: int) -> float:
    """The reward per fault at which a watcher racing `competitors - 1` others of equal speed breaks even."""
    if faults_per_year <= 0:
        return float("inf")
    return costs.per_year * competitors / faults_per_year


def break_even_self_bond_monkey(costs: Costs, faults_per_year: float, competitors: int, monkey_price: float,
                                slash_share: float = 1.0) -> float:
    """The self-bond, in MONKEY, whose slash pays a break-even reward."""
    reward = break_even_reward(costs, faults_per_year, competitors)
    return reward / (monkey_price * slash_share) if monkey_price > 0 else float("inf")


def operator_cover(costs: Costs, independent_watchers: int, own: Costs | None = None) -> float:
    """What the operator pays a year to keep `independent_watchers` running that it does not control, beside the one
    it runs itself (at `own`'s costs, by default the same), when watching does not pay: each at its full cost."""
    return (own or costs).per_year + costs.per_year * independent_watchers

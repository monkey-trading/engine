"""The models on cases worked by hand."""

import json
import math

import numpy as np
import pytest

from derive import quotes, references
from model import chain, holds, skew, tolerance, vote, watchers, window


# The window and the cap.

def test_intervals_merge_and_intersect():
    assert window.merge([(5, 7), (1, 3), (2, 4)]) == [(1, 4), (5, 7)]
    assert window.intersect([(0, 10), (20, 30)], [(5, 25)]) == [(5, 10), (20, 25)]


def test_the_first_up_moment():
    down = window.Down([(10, 20), (30, 40)])
    assert down.up_from(5) == 5
    assert down.up_from(15) == 20
    assert down.up_from(20) == 20
    assert down.down_at(35) and not down.down_at(25)


def test_the_take_is_nothing_in_the_window_the_cap_in_the_day_and_everything_after():
    landings = np.array([60.0, 3600.0, 3601.0, 86_399.0, 86_400.0])
    take = window.take(landings, 3600, 0.1, 1000.0)
    assert list(take) == [0.0, 100.0, 100.0, 100.0, 1000.0]


def test_a_blind_watcher_lands_after_catching_up():
    # One watcher, blind from 0 to 1000 s; the log runs at 100 commands a second, the replay at 1,100.
    setup = window.Setup((window.Watcher((0,)),), 1, detect_s=10, post_s=5, commands_per_s=100, replay_per_s=1100,
                         host=window.Outages(0, window.lognormal(1, 0)), provider=window.Outages(0, window.lognormal(1, 0)),
                         sequencer=window.Outages(0, window.lognormal(1, 0)))
    blind = window.Down([(0, 1000)])
    up = blind.up_from(0)
    ready = up + (up - 0) * 100 / (1100 - 100) + 15
    assert ready == pytest.approx(1115)
    landings, _ = window.simulate(setup, None, 1, 100, seed=1)
    assert np.all(landings == pytest.approx(15))  # no outages drawn: every attack lands after detection and posting


def test_shared_providers_blind_watchers_together():
    shared, n = window.provider_setups(3, "shared")
    assert n == 1 and all(w.providers == (0,) for w in shared)
    failover, n = window.provider_setups(2, "failover")
    assert n == 5 and failover[0].providers == (0, 1, 2) and failover[1].providers == (1, 2, 3)


# Bonds and holds.

def test_hold_lengths():
    # A megabyte in transactions of 94,884 bytes is 11 of them.
    assert holds.availability_hold_s(1_000_000, react_s=30, per_tx_s=2) == 30 + 11 * 2
    # 104,400 commands take 17 halvings; each the griefer's 30 minutes and the defender's 2, then a 6-hour proof.
    assert holds.replay_hold_s(104_400) == 17 * (1800 + 120) + 6 * 3600
    assert holds.vote_hold_s() == 24 * 3600


def test_doubling_bonds_buy_holds_cheapest_hour_first():
    kinds = [holds.Kind("price", 100.0, 10.0), holds.Kind("replay", 100.0, 5.0)]
    held, spent, count = holds.bought_hold(kinds, 1000.0)
    # Price at 100, 200, 400 (10 s each) and replay at 100, 200 (5 s each): 1000 spent.
    assert (held, spent, count) == (40.0, 1000.0, {"price": 3, "replay": 2})


def test_a_capped_multiple_and_inconclusive_votes_cheapen_holds():
    kinds = [holds.Kind("price", 100.0, 10.0, forfeit_inconclusive=0.2)]
    held, spent, _ = holds.bought_hold(kinds, 100.0, inconclusive=True, max_multiple=2)
    # 20, then 40 a challenge: 20 + 40 + 40 = 100 for three holds.
    assert (held, spent) == (30.0, 100.0)
    assert holds.inflation_cost(kinds[0], 8) == 700.0


def test_a_hold_costs_users_and_the_house():
    c = holds.hold_cost(86_400, withdrawals_per_day=365.0, distributions_per_day=100.0, flow_loss=0.5,
                        time_value_per_year=1.0)
    assert c["withdrawals_held"] == 365.0
    assert c["users"] == pytest.approx(365.0 * 0.5 / 365)
    assert c["house"] == 50.0


# Watchers.

def test_break_even_reward_and_self_bond():
    costs = watchers.Costs(server=1000, providers=0, data=0, bond_capital=10_000, capital_rate=0.1)
    assert costs.per_year == 2000
    assert watchers.break_even_reward(costs, faults_per_year=0.5, competitors=3) == 12_000
    assert watchers.break_even_self_bond_monkey(costs, 0.5, 3, monkey_price=0.01) == pytest.approx(1_200_000)
    assert math.isinf(watchers.break_even_reward(costs, 0.0, 1))


# The vote.

def test_quorum_failure_needs_no_attacker_weight():
    e = vote.Electorate(1e8, owner_share=0.0, other_turnout=0.1, pool_liquidity=1e7)
    assert vote.weight_to_block(e, vote.Rules(quorum=0.2)) == 0.0


def test_a_supermajority_makes_a_false_checkpoint_cheaper_to_keep():
    e = vote.Electorate(1e8, owner_share=0.5, other_turnout=0.0, pool_liquidity=1e7)
    simple = vote.weight_to_block(e, vote.Rules(majority=0.5))
    two_thirds = vote.weight_to_block(e, vote.Rules(majority=2 / 3))
    assert simple == pytest.approx(0.5) and two_thirds == pytest.approx(0.25)
    assert vote.weight_to_strike(e, vote.Rules(majority=2 / 3)) == pytest.approx(1.0)


def test_buying_through_the_pool():
    e = vote.Electorate(1e8, 0.5, 0.0, pool_liquidity=1e7)
    # $5M from a pool of $10M a side costs 10M x 5 / 5 = $10M: a $5M premium, plus half of $5M lost in the crash.
    assert vote.buy_cost(0.05, e, crash=0.5) == pytest.approx(5e6 + 2.5e6)
    assert math.isinf(vote.buy_cost(0.2, e, crash=0.5))


def test_bribes_need_stake_outside_the_honest_turnout():
    e = vote.Electorate(1e8, 0.6, 0.0, pool_liquidity=1e7)
    r = vote.Rules(slash=0.1)
    assert math.isinf(vote.bribe_cost(0.5, e, r, crash=0.5, internalised=False, lose_probability=0.1))
    assert vote.bribe_cost(0.3, e, r, crash=0.5, internalised=False, lose_probability=0.1) == pytest.approx(3e7 * 0.01)


# The skew.

def test_round_trips_fill_the_total_cap_best_edge_first():
    rows = skew.round_trips_per_day({"crypto": 25.0}, nav=30_500_000)
    # Crypto alone: each market at its cap floor, BTC-USD's $31.6M, SOL-USD's $5.62M and ETH-USD's $17.8M, $55M in
    # all, under the $61M total cap; 96 fifteen-minute cycles a day.
    assert rows["fx"] == 0.0
    edge_btc = (2 * 25 - 2 * 2.0) * 0.9
    edge_eth = (2 * 25 - 2 * 3.0) * 0.9
    edge_sol = (2 * 25 - 2 * 2.0) * 0.9
    expected = (31.6e6 * edge_btc + 17.8e6 * edge_eth + 5.62e6 * edge_sol) / 10_000 * 96
    assert rows["crypto"] == pytest.approx(expected)


def test_a_skew_at_level_2_pays_only_past_both_spreads():
    rows = skew.round_trips_per_day({"crypto": 11.0}, nav=30_500_000, stressed=True)
    assert rows["crypto"] == 0.0


# The chain.

def test_the_fit_and_a_publication(tmp_path):
    publish = [{"status": 1, "calldata_bytes": b, "entries": b // 500, "gas_used": 20_000 + 18 * b,
                "one_l1_gas": 2_500 + b} for b in (10_000, 50_000, 90_000)]
    store = [{"slots": 1, "gas_used": 44_000, "one_l1_gas": 2_568}, {"slots": 5, "gas_used": 134_000, "one_l1_gas": 2_568}]
    path = tmp_path / "m.json"
    path.write_text(json.dumps({"publish": publish, "store": store, "one": {"base_fee_wei": 10**7}}))
    f = chain.fit(path)
    assert f.base == pytest.approx(20_000) and f.per_byte == pytest.approx(18)
    assert f.l1_per_byte == pytest.approx(1) and f.l1_base == pytest.approx(2_500)
    assert f.slot_gas == 22_500 and f.max_tx_bytes == 90_000
    g = chain.publication_gas(f, 820, 100)
    assert g["calldata_bytes"] == 90_100 and g["transactions"] == 2
    assert chain.dollars(1e9, 1e7, 2000) == pytest.approx(20)


# Tolerances.

def test_quantiles_from_a_histogram():
    bins = np.array([0, 1, 2, 3, np.inf])
    hist = np.array([90, 9, 1, 0])
    assert tolerance.quantile(hist, bins, 0.5) == 1
    assert tolerance.quantile(hist, bins, 0.99) == 2
    assert tolerance.largest(hist, bins) == 3


def test_strata_by_volatility():
    edges = [(0.0, 0.003), (0.003, 0.005), (0.005, 0.009), (0.009, 0.02), (0.02, 0.2)]
    assert tolerance.stratum_of(0.001, edges) == 0
    assert tolerance.stratum_of(0.03, edges) == 4
    assert tolerance.stratum_of(0.5, edges) == 4
    assert tolerance.stratum_of(float("nan"), edges) is None


def test_the_proposal_takes_the_rule_leaving_the_least_room():
    rows = [
        {"rule": "trades±1s", "hours": "all", "quotes": 100, "empty_share": 0.2, "largest_outside": 1.0, "median_room": 0.5},
        {"rule": "trades±5s", "hours": "all", "quotes": 100, "empty_share": 0.005, "largest_outside": 3.2, "median_room": 1.0},
        {"rule": "candle 1m", "hours": "all", "quotes": 100, "empty_share": 0.0, "largest_outside": 0.5, "median_room": 9.0},
    ]
    assert tolerance.propose(rows) == {"crypto": 4.0, "crypto_rule": "trades±5s", "crypto_room_bps": 5.0}


# The observers and the references.

def test_the_observer_reads_the_later_stamped_host():
    books = {
        ("coinbase", "BTC"): (np.array([100, 200]), np.array([10.0, 11.0])),
        ("coinbase_exchange", "BTC"): (np.array([150, 250]), np.array([10.5, 11.5])),
    }
    assert quotes.view(books, "coinbase", "BTC", 220) == (11.0, 20)
    assert quotes.view(books, "coinbase", "BTC", 260) == (11.5, 10)
    assert quotes.view(books, "coinbase", "BTC", 50) is None


def test_distance_outside_a_range():
    assert references.outside(100.0, 99.0, 101.0) == 0.0
    assert references.outside(102.0, 99.0, 101.0) == pytest.approx(1 / 102 * 1e4)
    assert references.outside(98.0, 99.0, 101.0) == pytest.approx(1 / 98 * 1e4)


# The proposal.

def test_the_proposal_matches_the_bonds_the_study_prices():
    import tomllib
    from pathlib import Path

    import run

    proposal = tomllib.loads((Path(__file__).resolve().parents[1] / "results" / "proposal.toml").read_text())
    bonds = proposal["challenge_bonds"]
    assert {k: float(bonds[k]) for k in run.PROPOSED_BONDS} == run.PROPOSED_BONDS
    assert bonds["inconclusive_forfeit_bps"] / 10_000 == run.PROPOSED_INCONCLUSIVE_FORFEIT
    assert proposal["challenge_window"]["young_checkpoint_cap_bps"] / 10_000 in run.CAPS
    assert proposal["price_vote"]["quorum_bps"] == 2000 and proposal["price_vote"]["slash_bps"] == 1000

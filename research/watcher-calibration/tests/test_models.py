"""Tests of the study's models on cases worked by hand.

The file also tests the scripts in `derive/` and `fetch/` that feed the models, and the stages of `run.py`.
"""

import json
import math
from pathlib import Path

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


def quiet_setup(watchers=(window.Watcher((0,)),), **changes):
    none = window.Outages(0, window.lognormal(1, 0))
    fields = dict(poll_s=10, grace_s=0, commands_per_s=100, replay_per_s=1100, host=none, provider=none,
                  sequencer=none, congestion=none)
    return window.Setup(tuple(watchers), 1, **{**fields, **changes})


def test_a_blind_watcher_replays_from_when_it_went_blind():
    # The watcher is blind from 0 to 1,000 s, and the attack is at 990 s. The log from 0 to 990 s has 100 commands a
    # second. The watcher replays at 1,100 a second, which takes 90 s once the watcher is back. Detection then takes
    # 10 s and posting takes 5 s.
    blind = window.Down([(0, 1000)])
    ready = window.ready_at(blind, 990, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                            congestion=window.Down([]))
    assert ready == pytest.approx(1000 + 990 * 100 / 1100 + 15)


def test_a_watcher_up_at_the_attack_lands_after_detecting_and_posting():
    ready = window.ready_at(window.Down([(0, 100)]), 500, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                            congestion=window.Down([]))
    assert ready == 515


def test_congestion_slows_the_posting_and_a_new_outage_restarts_it():
    up = window.Down([])
    jammed = window.ready_at(up, 500, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                             congestion=window.Down([(400, 600)]))
    assert jammed == 570
    # The watcher is blind from 505 to 700 s, before it lands. It starts over at 700 s with nothing to replay,
    # because it had read the log past the checkpoint before it went blind.
    again = window.ready_at(window.Down([(505, 700)]), 500, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                            congestion=window.Down([]))
    assert again == 715
    # The watcher is blind from 505 to 512 s only, between its start and its landing at 515 s. It starts over at
    # 512 s.
    between = window.ready_at(window.Down([(505, 512)]), 500, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                              congestion=window.Down([]))
    assert between == 527


def test_a_watcher_blinded_during_its_replay_keeps_what_it_replayed():
    # The watcher is blind from 0 to 1,000 s, and the attack is at 990 s. The replay takes 90 s from 1,000 s. The
    # watcher is blind again from 1,030 to 2,000 s, which is 30 s into the replay. It replays the other 60 s from
    # 2,000 s, then detects for 10 s and posts in 5 s.
    blind = window.Down([(0, 1000), (1030, 2000)])
    ready = window.ready_at(blind, 990, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                            congestion=window.Down([]))
    assert ready == pytest.approx(2000 + 60 + 15)


def test_the_first_down_moment_in_a_span():
    down = window.Down([(5, 7), (10, 12)])
    assert down.first_down_in(0, 4) is None and down.first_down_in(0, 5) == 5
    assert down.first_down_in(6, 20) == 6 and down.first_down_in(7, 9.9) is None and down.first_down_in(8, 11) == 10


def test_a_shared_data_outage_blinds_every_watcher():
    landings, _ = window.simulate(quiet_setup(data=window.Outages(1000, window.lognormal(3600, 0))), None, 1, 2000, 1)
    # A thousand outages of one hour each in a year cover about a tenth of the year, so some attacks wait out an
    # outage.
    assert (landings > 600).mean() > 0.01
    clear, _ = window.simulate(quiet_setup(), None, 1, 2000, 1)
    assert (clear < 60).all()


def test_a_data_path_each_needs_every_watcher_blind_at_once():
    # There are two watchers and a thousand data outages of one hour each in a year, which is about a tenth of the
    # year. When the watchers share the path, both are blind together as often as one is. With a path each, both are
    # blind about a tenth as often.
    two = (window.Watcher((0,)), window.Watcher((0,)))
    data = window.Outages(1000, window.lognormal(3600, 0))
    shared, _ = window.simulate(quiet_setup(data=data, data_shared=True, watchers=two), None, 1, 4000, 1)
    each, _ = window.simulate(quiet_setup(data=data, data_shared=False, watchers=two), None, 1, 4000, 1)
    alone, _ = window.simulate(quiet_setup(data=data, data_shared=True), None, 1, 4000, 1)
    assert (shared > 600).mean() == pytest.approx((alone > 600).mean(), abs=0.01)
    assert (shared > 600).mean() > 0.05 and (each > 600).mean() < (shared > 600).mean() / 4


def test_shared_providers_blind_watchers_together():
    shared, n = window.provider_setups(3, "shared")
    assert n == 1 and all(w.providers == (0,) for w in shared)
    failover, n = window.provider_setups(2, "failover")
    assert n == 5 and failover[0].providers == (0, 1, 2) and failover[1].providers == (1, 2, 3)


# Bonds and holds.

def test_hold_lengths():
    # A megabyte in transactions of 94,884 bytes takes 11 transactions.
    assert holds.availability_hold_s(1_000_000, react_s=30, per_tx_s=2) == 30 + 11 * 2
    # 104,400 commands take 17 halvings. Each halving takes the griefer's 30 minutes and the defender's 2 minutes.
    # The proof then takes 6 hours.
    assert holds.replay_hold_s(104_400) == 17 * (1800 + 120) + 6 * 3600
    assert holds.vote_hold_s() == 24 * 3600


def test_the_longest_hold_is_searched_over_every_count():
    kinds = [holds.Kind("availability", 5_000.0, 54.0), holds.Kind("price", 100_000.0, 86_400.0, 0.5),
             holds.Kind("replay", 50_000.0, 54_240.0)]
    held, spent, count = holds.bought_hold(kinds, 1_000_000.0)
    # Taking the challenge with the lowest cost for each second of hold would buy 3 replay, 2 price and 6
    # availability challenges. Those hold about 93.3 hours. Three price challenges ($700k) and two replay
    # challenges ($150k) hold about 102.2 hours, and four availability challenges fit in what is left.
    assert count == {"availability": 4, "price": 3, "replay": 2}
    assert held == 4 * 54 + 3 * 86_400 + 2 * 54_240 and spent == 20_000 + 700_000 + 150_000 + 55_000
    # The result equals the best of every count, which the test tries directly.
    best = max((a * 54 + p * 86_400 + r * 54_240, -(holds.cumulative_costs(kinds[0], 1e6, False, math.inf)[a]
                + holds.cumulative_costs(kinds[1], 1e6, False, math.inf)[p]
                + holds.cumulative_costs(kinds[2], 1e6, False, math.inf)[r]))
               for a in range(6) for p in range(4) for r in range(5)
               if holds.cumulative_costs(kinds[0], 1e6, False, math.inf)[a]
               + holds.cumulative_costs(kinds[1], 1e6, False, math.inf)[p]
               + holds.cumulative_costs(kinds[2], 1e6, False, math.inf)[r] <= 1e6)
    assert held == best[0]


def test_a_quiet_month_halves_a_bond_and_stretches_a_long_hold():
    # The bonds are the proposed bonds at a multiple of 8, with a budget of $100M. Leaving the price kind alone for
    # a month at a time halves its bond. Price challenges between blocks of replay challenges therefore hold longer
    # than any count without halvings.
    hold = {"availability": holds.availability_hold_s(1_100_100), "price": holds.vote_hold_s(),
            "replay": holds.replay_hold_s(87 * 1200)}
    kinds = [holds.Kind(k, {"availability": 5e3, "price": 1e5, "replay": 5e4}[k], hold[k], 0.5) for k in hold]
    exact, _, _ = holds.bought_hold(kinds, 1e8, False, 8)
    halved, spent, counts = holds.halving_hold(kinds, 1e8, False, 8)
    assert halved > exact and spent <= 1e8
    # The holds of the counted challenges add up to the hold.
    assert sum(counts[k.name] * k.hold_s for k in kinds) == pytest.approx(halved)
    # With a budget too small for a quiet month to matter, the greedy search finds a hold at most as long as the
    # exact search's.
    assert holds.halving_hold(kinds, 1e6, False, 8)[0] <= holds.bought_hold(kinds, 1e6, False, 8)[0]


def test_a_capped_multiple_and_inconclusive_votes_cheapen_holds():
    price = holds.Kind("price", 100.0, 10.0, forfeit_inconclusive=0.2)
    costs = holds.cumulative_costs(price, 100.0, inconclusive=True, max_multiple=2)
    # The first challenge costs 20 and each later one costs 40, so three holds cost 20 + 40 + 40 = 100.
    assert list(costs) == [0.0, 20.0, 60.0, 100.0]
    # Raising the price bond to 8 times its base through inconclusive challenges forfeits a fifth of 100 + 200 + 400.
    assert holds.inflation_cost(price, 8) == pytest.approx(140.0)
    assert holds.inflation_cost(holds.Kind("replay", 100.0, 10.0), 8) == 700.0
    assert holds.sustained_hold_per_year(price, quiet_days=36.5) == (100.0, pytest.approx(200.0))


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
    e = vote.Electorate(1e8, owner_share=0.0, other_turnout=0.1, depth=1e7)
    assert vote.weight_to_block(e, vote.Rules(quorum=0.2)) == 0.0


def test_a_supermajority_makes_a_false_checkpoint_cheaper_to_keep():
    e = vote.Electorate(1e8, owner_share=0.5, other_turnout=0.0, depth=1e7)
    simple = vote.weight_to_block(e, vote.Rules(majority=0.5))
    two_thirds = vote.weight_to_block(e, vote.Rules(majority=2 / 3))
    assert simple == pytest.approx(0.5) and two_thirds == pytest.approx(0.25)
    assert vote.weight_to_strike(e, vote.Rules(majority=2 / 3)) == pytest.approx(1.0)


def test_buying_new_stake_pays_its_impact_and_its_fall():
    e = vote.Electorate(1e8, 0.5, 0.0, depth=1e7)
    # The purchase is $5M against $10M of depth. The price rises by a half, so the average price rises by a quarter,
    # which is a premium of $1.25M. Half of the $5M is lost in the crash.
    assert vote.buy_cost(0.05, e, crash=0.5) == pytest.approx(1.25e6 + 2.5e6)


def test_new_stake_and_bribes_mix_against_the_owners_majority():
    # The owner's 51% votes, and a tenth of the rest votes, with $175M staked. The attacker switches the 4.9% that
    # votes, recruits the 44.1% that does not, and buys the 2% beyond that. Bribes that count the fall pay 51 cents
    # for each dollar of stake.
    e = vote.Electorate(175e6, 0.51, 0.1, depth=175e6)
    share = vote.weight_to_block(e, vote.Rules())
    bribed = (0.049 + 0.441) * 175e6 * (0.1 * 0.1 + 0.5)
    bought = vote.buy_cost(0.02, e, crash=0.5)
    assert vote.corruption_cost(share, e, vote.Rules(), crash=0.5, internalised=True) == pytest.approx(bribed + bought, rel=1e-3)
    # The cost is no more than the cost of any mix found on a fine grid.
    grid = min(vote.buy_cost(share * i / 5000, e, 0.5) + vote.bribe_cost(e, vote.Rules(), 0.5, True, 0.1, "keep", share * i / 5000)
               for i in range(5001))
    assert vote.corruption_cost(share, e, vote.Rules(), crash=0.5, internalised=True) <= grid + 1


def test_abstention_breaks_quorum_unless_the_owner_alone_reaches_it():
    r = vote.Rules(quorum=0.2)
    # There is no owner and turnout is 30%. Paying a tenth of the stake to abstain leaves exactly 20%, which
    # equals the quorum. The cost is that of taking turnout down to exactly the quorum. The model treats the quorum
    # as met at that point, because `weight_to_block` and `bribe_weights` count only `h < quorum` as missing it.
    e = vote.Electorate(1e8, 0.0, 0.3, depth=1e8)
    assert vote.abstention_cost(e, r, crash=0.5, internalised=True) == pytest.approx(0.1 * 1e8 * 0.5)
    assert vote.abstention_cost(e, r, crash=0.5, internalised=False) == 0.0
    assert math.isinf(vote.staked_value_needed(75.86e6, e, r, 0.5, internalised=False))
    # The owner's 25% reaches the quorum alone.
    assert math.isinf(vote.abstention_cost(vote.Electorate(1e8, 0.25, 0.3, 1e8), r, 0.5, True))


def test_a_switched_voter_counts_twice():
    # There is no trusted stake and honest turnout is 30%. Switching 15% of the stake leaves 15% on each side, and
    # the challenge fails.
    e = vote.Electorate(1e8, 0.0, 0.3, depth=1e7)
    r = vote.Rules(slash=0.1)
    assert vote.bribe_weights(e, r) == (pytest.approx(0.15), 0.0)
    assert vote.bribe_cost(e, r, crash=0.5, internalised=False, lose_probability=0.1) == pytest.approx(1.5e7 * 0.01)


def test_the_owners_majority_cannot_be_bribed_away():
    e = vote.Electorate(1e8, 0.51, 0.1, depth=1e7)
    assert vote.bribe_weights(e, vote.Rules()) == (math.inf, math.inf)
    assert math.isinf(vote.bribe_cost(e, vote.Rules(), crash=0.5, internalised=True, lose_probability=0.1))


def test_a_strike_needs_recruited_stake_to_reach_quorum():
    e = vote.Electorate(1e8, 0.0, 0.1, depth=1e7)
    switched, recruited = vote.bribe_weights(e, vote.Rules(quorum=0.2), attack="strike")
    assert switched == pytest.approx(0.05) and recruited == pytest.approx(0.1)
    # A tenth of the stake bought outweighs the honest tenth. The total stake becomes 110% of what it was, so the
    # quorum needs 22% revealed.
    assert vote.bribe_weights(e, vote.Rules(quorum=0.2), attack="strike", bought=0.1) == (0.0, pytest.approx(0.02))
    # Bought alone, 12.5% reaches the quorum, because the revealed 0.225 is 20% of the new total of 1.125.
    assert vote.weight_to_strike(e, vote.Rules(quorum=0.2)) == pytest.approx(0.125)


# The skew.

def test_round_trips_fill_the_total_cap_best_edge_first():
    rows = skew.round_trips_per_day({"crypto": 25.0}, nav=30_500_000)
    # Only crypto has a skew. Each market holds a one-sided position of 80% of its cap floor, which is up to level
    # 1's utilisation trigger of 80%. The cap floors are $31.6M for BTC-USD, $5.62M for SOL-USD and $17.8M for
    # ETH-USD. This position earns more than a position of 95% of the cap, which pays level 1's spreads. The
    # positions total $44.0M, which is under the $61M total cap. A cycle takes 25 s, and the fee then takes 82% of
    # the gain.
    assert skew.HOLD_S == 25 and skew.PROFIT_FEE == pytest.approx(0.8174)
    assert skew.utilisation_levels() == [(0.8, 0), (0.95, 1)]
    assert rows["fx"] == 0.0
    keep, cycles = 1 - skew.PROFIT_FEE, 86400 / 25
    edge_btc = (2 * 25 - 2 * 2.0) * keep
    edge_eth = (2 * 25 - 2 * 3.0) * keep
    edge_sol = (2 * 25 - 2 * 2.6) * keep  # SOL-USD's first band is 2.6 bps.
    expected = 0.8 * (31.6e6 * edge_btc + 17.8e6 * edge_eth + 5.62e6 * edge_sol) / 10_000 * cycles
    assert rows["crypto"] == pytest.approx(expected)
    # The index markets have a skew of 10 bps as well. Crypto's edges go first. The $16.98M of the total cap that is
    # left goes to the best index edges, which are US500's and US30's first bands of 0.7 bp. Those markets are open
    # 23 hours a day on five days of seven.
    both = skew.round_trips_per_day({"crypto": 25.0, "index": 10.0}, nav=30_500_000)
    assert both["crypto"] == pytest.approx(expected)
    index_cycles = 23 * 5 / 7 * 3600 / skew.HOLD_S
    left = 61e6 - 0.8 * 55.02e6
    assert both["index"] == pytest.approx(left * (2 * 10 - 2 * 0.7) * keep / 10_000 * index_cycles)
    # A round trip pays while the skew is larger than its fills' spread. Offsetting accounts then take it past every
    # cap.
    assert skew.trips_pay(2.1, 2.0) and not skew.trips_pay(2.0, 2.0)


def test_the_fee_curve_rewards_a_25_second_round_trip_most():
    # The curve takes the whole gain up to 10 s, 82% at 24.596 s, and 10% from 15 minutes. Keeping 18% of the gain
    # every 25 s is about seven times as much as keeping 90% every 900 s.
    assert skew.profit_fee(9.9) == 1.0 and skew.profit_fee(24.596) == pytest.approx(0.82)
    assert skew.profit_fee(900) == 0.1 and skew.profit_fee(10_000) == 0.1
    assert (1 - skew.profit_fee(25)) / 25 > 6.5 * (1 - skew.profit_fee(900)) / 900


def test_stress_level_2_charges_its_minimum_and_four_times_the_size_spread():
    assert skew.stress_spread_bps(2.0, 0) == 2.0
    assert skew.stress_spread_bps(2.0, 1) == 2 + 2 * 2.0
    assert skew.stress_spread_bps(2.0, 2) == 10 + 4 * 2.0
    # BTC-USD's first band of 2 bps costs 18 bps a fill at level 2, so a skew of 17.9 bps earns nothing. The other
    # crypto markets have wider first bands, so they earn nothing as well.
    assert skew.round_trips_per_day({"crypto": 17.9}, nav=30_500_000, stressed=True)["crypto"] == 0.0
    assert skew.round_trips_per_day({"crypto": 18.1}, nav=30_500_000, stressed=True)["crypto"] > 0.0



def test_a_skew_either_way_raises_the_mean_size():
    # A standard normal distance averages sqrt(2 / pi). A skew of 3 standard deviations moves nearly the whole
    # distance with it.
    assert skew.mean_size(0.0, 0.0, 1.0) == pytest.approx(math.sqrt(2 / math.pi))
    assert skew.mean_size(3.0, 0.0, 1.0) == pytest.approx(3.0, abs=0.01)
    assert skew.mean_size(1.0, 0.5, 1.0) == pytest.approx(skew.mean_size(-1.0, 0.5, 1.0))


def test_the_size_test_bounds_skim_and_round_trips_together():
    # The arguments are $100M of client fills an hour and a headroom of 0.5 bps. The distance has a standard
    # deviation of 1 bp. The spread is 2 bps and the cap is $10M.
    r = skew.under_size_test(1e8, 0.5, 0.0, 1.0, 11.0, 2.0, 1e7)
    x = np.linspace(0, 11, 229)
    rise = skew.mean_size(x, 0.0, 1.0) - skew.mean_size(0.0, 0.0, 1.0)
    # A fill at the spread of 2 bps raises the mean size past the headroom, so diluting costs something. The skim
    # stops a little past what the headroom alone allows.
    assert skew.mean_size(2.0, 0.0, 1.0) - skew.mean_size(0.0, 0.0, 1.0) > 0.5
    alone = x[rise <= 0.5].max()
    assert alone <= r["client_skew_bps"] < 3.0 and r["own_notional"] == 0.0
    assert r["skim"] == pytest.approx(r["client_skew_bps"] * 1e8 / 1e4)
    # With no client flow to hide among, the signer's own fills take nothing.
    assert skew.under_size_test(0.0, 0.5, 0.0, 1.0, 11.0, 2.0, 1e7)["total"] == 0.0
    # Where the test binds, a round trip does not pay at any volume. The headroom that it uses costs more to buy
    # back with diluting fills than the skew earns past the spread. Without the buy-back, it would pay. The test
    # therefore fails if the buy-back term is dropped or is added instead of subtracted.
    assert not r["trips_pay"]
    # A round trip pays only once the headroom is free. At 0.8 bps the dilution costs something and the round trip
    # does not pay. At 0.9 bps the break-even fills dilute at no cost and the round trip pays.
    assert not skew.under_size_test(1e7, 0.8, 0.0, 1.8, 11.0, 2.0, 5e6)["trips_pay"]
    assert skew.under_size_test(1e7, 0.9, 0.0, 1.8, 11.0, 2.0, 5e6)["trips_pay"]


def test_free_dilution_leaves_the_skim_at_the_room():
    # The headroom is 1.2 bps. A fill at the spread of 2 bps raises the mean size by less than that. The signer's
    # break-even fills therefore dilute at no cost, so the client skew and the own skew reach the per-quote room.
    assert skew.dilution_cost(1.2, 0.0, 1.8, 2.0) == (0.0, 2.0)
    r = skew.under_size_test(1e7, 1.2, 0.0, 1.8, 11.0, 2.0, 5e6)
    assert r["client_skew_bps"] == 11.0 and r["own_skew_bps"] == 11.0 and r["own_notional"] == 2 * 3600 / skew.HOLD_S * 0.8 * 5e6
    assert r["trips_pay"]
    # A headroom that no fill fits inside leaves no dilution at all.
    assert math.isinf(skew.dilution_cost(0.0, 0.0, 1.0, 2.0)[0])



def test_the_binding_spread_is_the_narrowest_whose_fill_uses_the_headroom():
    # The honest distance is a normal distribution with a mean of 0 and a standard deviation of 1. A fill skewed by
    # 1 bp raises the mean size from 0.798 to 1.167 bps, which is a rise of 0.369.
    rise = float(skew.mean_size(1.0, 0.0, 1.0) - skew.mean_size(0.0, 0.0, 1.0))
    assert rise == pytest.approx(0.3687, abs=1e-4)
    assert skew.binding_spread(rise - 0.01, 0.0, 1.0) == pytest.approx(1.0)
    assert skew.binding_spread(rise + 0.01, 0.0, 1.0) == pytest.approx(1.1)
    assert math.isnan(skew.binding_spread(math.inf, 0.0, 1.0))


def test_crypto_positions_under_the_size_test_share_the_total_cap():
    import run

    # Every crypto market's headroom lets break-even fills dilute at no cost. Each market therefore holds positions
    # of 80% of its cap for round trips, and the index markets' round trips take only what is left of the total cap.
    tests = {s: {"headroom_bps": 1.2, "mean_bps": 0.0, "sd_bps": 3.0} for s in ("BTC", "ETH", "SOL")}
    by_class, by_market = run.size_test_rows("launch", 1.0, tests, {**run.INTERIM_TOLERANCE_BPS, "crypto": 11.4})
    held = sum(0.8 * skew.flow.market_cap(m, run.LIQUIDITY_FLOOR) for m in skew.flow.launch_markets()
               if m.asset_class == "crypto")
    assert all(r["own_notional_per_hour"] > 0 and not r["binds"] for r in by_market)
    others = {**run.INTERIM_TOLERANCE_BPS, "crypto": 0.0}
    left = skew.round_trips_per_day(others, run.LIQUIDITY_FLOOR, room=61e6 - held)["index"]
    assert next(r for r in by_class if r["class"] == "index")["own_round_trips_per_day"] == pytest.approx(left)
    assert left < skew.round_trips_per_day(others, run.LIQUIDITY_FLOOR)["index"]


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
    post = {"gas_used": 160_000, "one_l1_gas": 2_800, "calldata_bytes": 324}
    v3 = chain.checkpoint_gas(f, post, hybrid=True, v3=True, first_post_excess=30_000)
    extra = chain.MLDSA_CALLDATA_BYTES + chain.V3_EXTRA_CALLDATA_BYTES
    assert v3["calldata_bytes"] == 324 + extra
    # The gas of the ML-DSA check is the hybrid first post's call less an ECDSA first post's, which is 137,726 +
    # 30,000.
    assert v3["execution_gas"] == pytest.approx(160_000 + 16 * extra + (1_811_340 - 167_726) + 4 * 22_500)
    snapshot = json.loads((Path(__file__).resolve().parents[1] / "data" / "derived" / "mldsa_snapshot.json").read_text())
    assert snapshot["postCheckpointHybridCold"] == chain.HYBRID_POST_CALL_GAS
    assert v3["data_gas"] == pytest.approx(2_800 + extra)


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


def test_the_supported_rules_are_the_fill_tests_windows():
    assert all(tolerance.supported(f"trades±{w // 1000}s") for w in references.FILL_WINDOWS_MS)
    assert not any(tolerance.supported(r) for r in ("candle 1m", "Kraken's published candle 1m"))


def _rule_row(rule, empty_share, largest, room, symbol="BTC", source="coinbase"):
    return {"symbol": symbol, "source": source, "rule": rule, "hours": "all", "quotes": 100,
            "empty_share": empty_share, "largest_outside": largest, "median_room": room}


def _rules():
    rows = []
    for symbol, source in (("BTC", "coinbase"), ("BTC", "kraken")):
        rows += [_rule_row("trades±1s", 0.2, 1.0, 0.5, symbol, source),
                 _rule_row("trades±5s", 0.005, 3.2, 1.0, symbol, source),
                 _rule_row("candle 1m", 0.0, 0.5, 0.2, symbol, source)]
    # Kraken's published candle has rows for Kraken alone.
    return rows + [_rule_row("Kraken's published candle 1m", 0.0, 0.1, 0.1, "BTC", "kraken")]


def test_the_proposal_takes_the_rule_leaving_the_least_room():
    # The candle rules leave the least room, but the hourly fill test has no statistic for them. The proposal
    # therefore takes the rule with the least room among the trade windows, over every source.
    assert tolerance.propose(_rules()) == {"crypto": 4.0, "crypto_rule": "trades±5s", "crypto_room_bps": 5.0}
    assert tolerance.supported("trades±10s") and not tolerance.supported("candle 1m")
    # A trade window with rows for one source only is not a rule that the whole recording supports.
    partial = [r for r in _rules() if not (r["rule"] == "trades±5s" and r["source"] == "kraken")]
    assert tolerance.propose(partial) == {}


def test_the_fill_test_takes_the_shortest_window_with_a_trade_at_nearly_every_stamp():
    # Every BTC timestamp has a trade within 2 s. For SOL, 1.5% of timestamps have no trade within 2 s and 0.5% have
    # none within 5 s. The shares are counted against the 30 s window.
    keys, fills = [], []
    for symbol, counts in (("BTC", (1000, 1000, 1000)), ("SOL", (985, 995, 1000))):
        for rule, n in zip(("trades±2s", "trades±5s", "trades±30s"), counts):
            keys.append(f"{symbol}|{rule}|2026121417")
            fills.append([n, 0, 0, 0, 0, 0])
    refs = {"fill_keys": np.array(keys), "fills": np.array(fills, dtype=float)}
    rule, empty = tolerance.propose_fill_window(refs)
    assert rule == "trades±5s" and empty["trades±2s"]["SOL"] == pytest.approx(0.015)
    assert tolerance.propose_fill_window(refs, max_empty=0.02)[0] == "trades±2s"
    assert tolerance.window_ms("trades±30s") == 30_000


def test_a_skew_stage_without_size_test_statistics_removes_the_stale_table(tmp_path, monkeypatch):
    import run
    from model import report

    proposal = tolerance.propose(_rules())
    assert proposal["crypto_rule"].startswith("trades")
    monkeypatch.setattr(run, "RESULTS", tmp_path)
    # The fill test has statistics for no rule that the recording supports, so there is no aggregate. The directory
    # holds a table from an earlier run.
    (tmp_path / "tolerance.json").write_text(json.dumps({"proposal": proposal, "aggregate": {}}))
    (tmp_path / "skew_size_test.csv").write_text("flow,market\nlaunch,BTC-USD\n")
    run.stage_skew()
    assert not (tmp_path / "skew_size_test.csv").exists()
    assert "Under the hourly size test" not in report.skew_section(tmp_path)


# The observers and the references.

def test_the_logged_index_keeps_the_later_stamped_quote():
    qs = [(1000, 1, "coinbase", 990, 100.0), (1001, 1, "kraken", 995, 100.1),
          (1002, 1, "coinbase", 980, 99.0), (1003, 1, "coinbase", 1010, 100.2)]
    # The index does not store an older Coinbase quote. A quote with a timestamp ahead of the command counts at the
    # command's time.
    assert quotes.logged_indices(qs)[1:] == pytest.approx([100.05, 100.05, 100.15])
    assert math.isnan(quotes.logged_indices(qs)[0])


def test_the_logged_index_follows_the_divergence_limit():
    # The limit is 25 bps of the median. The divergence check truncates the spread, as a share of the median,
    # to whole bps. A spread of 25.97 bps therefore passes, and a spread of 26.96 bps does not.
    assert quotes.index_of([100.0, 100.26]) == pytest.approx(100.13)
    assert math.isnan(quotes.index_of([100.0, 100.27]))
    assert math.isnan(quotes.index_of([100.0]))


def test_a_freshness_line_carries_the_mid_before_it(tmp_path):
    import gzip

    t = 1_797_267_600_000
    with gzip.open(tmp_path / "kraken-2026121417.txt.gz", "wt") as fh:
        fh.write(f"B BTC 1 {t + 1000} 99 101\nK BTC 2 {t + 2000}\nB BTC 3 {t + 2500} 100 102\nK BTC 4 {t + 3600}\n"
                 "B BTC 5 12345678901234567890 1 2\n")  # The reader skips a line with a garbled timestamp.
    stamps, mids = quotes.recording(tmp_path, {"2026121417"})[("kraken", "BTC")]
    assert list(stamps - t) == [1000, 2000, 2500, 3600] and list(mids) == [100.0, 100.0, 101.0, 101.0]
    assert quotes.view({("kraken", "BTC"): (stamps, mids)}, "kraken", "BTC", t + 2400) == (100.0, 400)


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
    assert bonds["max_multiple"] == run.PROPOSED_MAX_MULTIPLE
    assert proposal["challenge_window"]["young_checkpoint_cap_bps"] / 10_000 in run.CAPS
    assert proposal["price_vote"]["quorum_bps"] == 2000 and proposal["price_vote"]["slash_bps"] == 1000


def test_the_proposal_matches_the_tolerances_and_watchers_the_stages_give():
    import tomllib
    from pathlib import Path

    results = Path(__file__).resolve().parents[1] / "results"
    proposal = tomllib.loads((results / "proposal.toml").read_text())
    summary = json.loads((results / "tolerance.json").read_text())
    rule = summary["proposal"]["crypto_rule"]
    assert proposal["price_tolerance"]["reference_window"] == tolerance.window_ms(rule)
    assert proposal["price_fill_test"]["reference_window"] == tolerance.window_ms(summary["fill_test_rule"])
    assert proposal["price_tolerance"]["crypto"] == summary["proposal"]["crypto"]
    bounds = {f"{s}-USD": {k: round(b["catches_bps"], 2) for k, b in a["applied"].items()}
              for s, a in summary["aggregate"]["launch"].items()}
    assert proposal["price_fill_test"]["bound_bps"] == bounds
    edges = {m: [round(hi, 5) for _, hi in e[:-1]] for m, e in tolerance.strata().items()}
    assert proposal["price_fill_test"]["stratum_upper_volatility"] == edges
    assert proposal["price_fill_test"]["z"] == round(tolerance.z_for(tolerance.FALSE_FAILURES_PER_YEAR), 2)
    multiple = proposal["challenge_bonds"]["max_multiple"]
    assert float(proposal["watchers"]["challenge_capital_each"]) == watchers.able_after_inflation(multiple).bond_capital
    assert json.loads((results / "watchers.json").read_text())["bond_capital"]["after inflation"] == (
        watchers.able_after_inflation(multiple).bond_capital)


def test_the_fill_test_bound_from_honest_hours():
    keys = np.array(["BTC|trades±10s|h1", "BTC|trades±10s|h2", "BTC|trades±2s|h1"])
    # There are two hours of 100 timestamps each. The distances have a mean of 0 and a standard deviation of 1 bp.
    # Their sizes average 0.7 bps in one hour and 0.9 bps in the other.
    fills = np.array([[100, 0, 100, 10, 100, 70], [100, 0, 100, 30, 100, 90], [100, 50, 100, 0, 100, 10]], dtype=float)
    a = tolerance.aggregate({"fill_keys": keys, "fills": fills})["BTC"]
    assert a["hours"] == 2 and a["hourly_mean_size_bps"] == pytest.approx(0.8)
    spread = np.std([0.7, 0.9], ddof=1)
    sampling = math.sqrt(1.0 - 0.8**2) / math.sqrt(a["independent_fills"])
    assert a["catches_bps"] == pytest.approx(0.8 + tolerance.z_for(1.0) * math.sqrt(spread**2 + sampling**2))
    # A spread that is 25% wider leaves the same headroom fewer standard deviations, so honest hours fail more
    # often.
    wider = (a["headroom_bps"] / math.sqrt((1.25 * spread) ** 2 + sampling**2))
    assert a["failures_if_spread_wider"] == pytest.approx(math.erfc(wider / math.sqrt(2)) / math.erfc(a["z"] / math.sqrt(2)))
    assert a["failures_if_spread_wider"] > 1
    # One false failure a year across three markets' 26,280 hours is a one-sided probability of 3.8e-5.
    assert tolerance.z_for(1.0) == pytest.approx(3.96, abs=0.01)


def test_a_thin_stratum_takes_the_nearest_more_volatile_bound():
    import run

    # Stratum 0 has too few hours for a bound. Strata 1 and 2 have their own. Stratum 3 has too few hours, and
    # stratum 4 has none at all.
    strata = {"0": {"hours": 4, "hourly_mean_size_bps": 0.7, "mean_bps": 0.0, "sd_bps": 1.0},
              "1": {"hours": 12, "hourly_mean_size_bps": 1.0, "mean_bps": 0.0, "sd_bps": 1.4, "catches_bps": 1.9},
              "2": {"hours": 11, "hourly_mean_size_bps": 1.4, "mean_bps": 0.0, "sd_bps": 2.0, "catches_bps": 2.6},
              "3": {"hours": 3, "hourly_mean_size_bps": 2.0, "mean_bps": 0.0, "sd_bps": 3.0}}
    got = tolerance.applied(strata, 5)
    assert got == {"0": {"from": "1", "catches_bps": 1.9}, "1": {"from": "1", "catches_bps": 1.9},
                   "2": {"from": "2", "catches_bps": 2.6}}
    a = {"strata": strata, "applied": got, "mean_bps": 0.0, "sd_bps": 2.0, "hourly_mean_size_bps": 1.2}
    tests = run.stratum_tests(a, [0.5, 0.3, 0.15, 0.04, 0.01])
    # The calm hours keep their own statistics under stratum 1's bound, so their headroom is larger than stratum 1's.
    assert [t[0] for t in tests] == ["0", "1", "2", "3", "4"]
    assert tests[0][2] is strata["0"] and tests[0][3] == pytest.approx(1.2)
    assert tests[1][3] == pytest.approx(0.9) and tests[2][3] == pytest.approx(1.2)
    # Strata 3 and 4 are more volatile than any stratum with a bound. They are untested, and they keep their own
    # statistics or the pooled statistics.
    assert tests[3][2] is strata["3"] and math.isinf(tests[3][3])
    assert tests[4][2] is a and math.isinf(tests[4][3])


def test_unequal_fill_sizes_count_as_fewer_fills():
    # A very large number of fills fills every slot, so they count as 360. Equal sizes over 360 fills count as 180,
    # which is half the slots' worth, because each slot holds a Poisson count. Sizes of 1 and 9 in equal numbers
    # have a mean of 5 and a second moment of 41, and they count for less.
    assert tolerance.effective_fills(1e9, 1.0, 1.0) == pytest.approx(360, rel=1e-6)
    assert tolerance.effective_fills(360, 1.0, 1.0) == pytest.approx(180)
    assert tolerance.effective_fills(360, 5.0, 41.0) == pytest.approx(360 / (1 + 41 / 25))


def test_the_fill_test_signs_the_index_by_the_move_before(tmp_path):
    import gzip

    # BTC-USD trades at 100 on both venues. The logged index rises from 100 to 100.1 over 6 s.
    for venue in ("coinbase", "kraken"):
        path = tmp_path / "history" / venue / "BTC-USD" / "2026121417.jsonl.gz"
        path.parent.mkdir(parents=True)
        with gzip.open(path, "wt") as fh:
            fh.write("\n".join(json.dumps([ms, 100.0, 1.0]) for ms in range(1_797_267_600_000, 1_797_267_620_000, 500)))
    t0 = 1_797_267_605_000
    qs = [(t0, 1, "coinbase", t0, 100.0), (t0, 1, "kraken", t0, 100.0),
          (t0 + 6000, 1, "coinbase", t0 + 6000, 100.1), (t0 + 6000, 1, "kraken", t0 + 6000, 100.1)]
    stats = references.fill_test(qs, quotes.logged_indices(qs), tmp_path)
    n, s, ss, signed, _, size = stats[("BTC", "trades±10s", "2026121417")]
    # The first index has no earlier index 5 s before it. The second is 10 bps above the trades, and it has risen,
    # so it counts as +10.
    assert n == 1 and signed == pytest.approx(0.1 / 100 * 1e4) and size == pytest.approx(10.0)


def test_a_trade_gap_counts_where_it_overlaps_its_hour(tmp_path):
    import gzip

    # The time 2026-12-14 17:00 UTC is 1_797_267_600_000. Kraken prints a trade at 16:59:50, then at 17:00:30,
    # 17:01:00 and 17:02:15. The first gap, 40 s, overlaps the hour. The longest gap inside the hour is 75 s.
    start = 1_797_267_600_000
    path = tmp_path / "history" / "kraken" / "ETH-USD" / "2026121417.jsonl.gz"
    path.parent.mkdir(parents=True)
    with gzip.open(path, "wt") as fh:
        fh.write("\n".join(json.dumps([ms, 100.0, 1.0]) for ms in (start + 135_000, start - 10_000, start + 30_000,
                                                                   start + 60_000)))
    assert references.gaps(tmp_path) == {("ETH-USD", "kraken", "2026121417"): 75_000}
    # Trades then arrive each minute to 17:57:35. The next hour's pull has its first trade at 18:01:40. The pair of
    # trades that bound the gap falls in neither pull's minute on either side, so the gap of 4 minutes 5 s counts
    # whole in both hours.
    with gzip.open(path, "at") as fh:
        fh.write("".join("\n" + json.dumps([start + ms, 100.0, 1.0]) for ms in range(155_000, 3_455_001, 60_000)))
    later = tmp_path / "history" / "kraken" / "ETH-USD" / "2026121418.jsonl.gz"
    with gzip.open(later, "wt") as fh:
        fh.write(json.dumps([start + 3_700_000, 100.0, 1.0]))
    assert references.gaps(tmp_path) == {("ETH-USD", "kraken", "2026121417"): 245_000,
                                         ("ETH-USD", "kraken", "2026121418"): 245_000}
    # Hour 19 is not fetched, and hour 20 is fetched with a trade at 20:00:30. Nothing is measured across the
    # missing hour.
    with gzip.open(tmp_path / "history" / "kraken" / "ETH-USD" / "2026121420.jsonl.gz", "wt") as fh:
        fh.write("\n".join(json.dumps([start + 3 * 3_600_000 + ms, 100.0, 1.0]) for ms in (30_000, 50_000)))
    got = references.gaps(tmp_path)
    assert got[("ETH-USD", "kraken", "2026121418")] == 245_000 and got[("ETH-USD", "kraken", "2026121420")] == 20_000


def test_the_observer_comparison_on_a_hand_case(tmp_path):
    import gzip

    with gzip.open(tmp_path / "kraken-2026121417.txt.gz", "wt") as fh:
        fh.write("B BTC 1 1797267601000 99 101\nB BTC 2 1797267602000 100 102\n")
    with gzip.open(tmp_path / "coinbase-2026121417.txt.gz", "wt") as fh:
        fh.write("B BTC 1 1797267601500 100 102\n")
    qs = [(1797267602100, 1, "kraken", 1797267602000, 101.0), (1797267602100, 1, "coinbase", 1797267601600, 101.1),
          (1797267612100, 1, "kraken", 1797267611000, 101.0)]
    hist, counts = quotes.compare(qs, {"here": tmp_path})
    k = ("here", "BTC", "kraken", "2026121417")
    # The first Kraken quote matches its book exactly. The later one is 9 s past Kraken's newest book, so it has no
    # view.
    assert list(counts[k][:3]) == [2, 1, 1]
    c = ("here", "BTC", "coinbase", "2026121417")
    assert counts[c][0] == 1 and counts[c][3] == round(0.1 / 101.0 * 1e4 * 1e4)
    # Both sources are fresh at the first command. The logged index is (101 + 101.1) / 2, and it is compared with the
    # observer's 101.
    i = ("here", "BTC", "index", "2026121417")
    assert counts[i][0] >= 1


def test_a_fresh_logs_segment_is_read_beside_an_earlier_logs_extract(tmp_path):
    import gzip

    # An earlier log's segment 000000, whose first timestamp is 1,000, was stored as its quotes. A fresh log's segment
    # 000000 begins at 5,000, and the reader reads it too.
    log, quotes_dir = tmp_path / "data" / "log", tmp_path / "quotes"
    log.mkdir(parents=True)
    quotes_dir.mkdir()
    with gzip.open(quotes_dir / "1000-000000.tsv.gz", "wt") as fh:
        fh.write("1000\t1\tkraken\t990\t100.0\n")
    entry = {"seq": 0, "ts": 5000, "cmd": {"type": "prices", "market": 1,
                                         "quotes": [{"source": "kraken", "ts": 4990, "mid": "101.0"}]}}
    (log / "000000.jsonl").write_text(json.dumps(entry, separators=(",", ":")) + "\n")
    assert [q[0] for q in quotes.node_quotes(log)] == [1000, 5000]
    # The reader reads the same log's extract and segment once.
    (log / "000000.jsonl").rename(log / "000001.jsonl")
    with gzip.open(quotes_dir / "5000-000001.tsv.gz", "wt") as fh:
        fh.write("5000\t1\tkraken\t4990\t101.0\n")
    assert [q[0] for q in quotes.node_quotes(log)] == [1000, 5000]


def test_a_segment_extracted_while_the_quotes_are_read_counts_once(tmp_path, monkeypatch):
    import gzip

    log, quotes_dir = tmp_path / "data" / "log", tmp_path / "quotes"
    log.mkdir(parents=True)
    quotes_dir.mkdir()
    entry = {"seq": 0, "ts": 5000, "cmd": {"type": "prices", "market": 1,
                                         "quotes": [{"source": "kraken", "ts": 4990, "mid": "101.0"}]}}
    segment = log / "000003.jsonl"
    segment.write_text(json.dumps(entry, separators=(",", ":")) + "\n")
    named = quotes.first_stamp

    def extracted_as_named(path):
        # The extractor runs between the listing of the segments and the scan of the extracts. It writes the extract
        # and removes the segment.
        stamp = named(path)
        with gzip.open(quotes_dir / f"{stamp}-{path.stem}.tsv.gz", "wt") as fh:
            fh.write("5000\t1\tkraken\t4990\t101.0\n")
        path.unlink()
        return stamp

    monkeypatch.setattr(quotes, "first_stamp", extracted_as_named)
    assert [q[0] for q in quotes.node_quotes(log)] == [5000]


def test_the_log_is_streamed_by_the_hour_of_each_quotes_stamp(tmp_path):
    import gzip

    # There are commands at 17:59:59.4 and 18:00:00.2, where 2026-12-14 18:00 UTC is 1_797_271_200_000. The second
    # command carries a quote with the timestamp 17:59:59.5. A command at 19:00:00 is the recording's end.
    h18 = 1_797_271_200_000
    log, quotes_dir = tmp_path / "data" / "log", tmp_path / "quotes"
    log.mkdir(parents=True)
    quotes_dir.mkdir()
    rows = [(h18 - 600, 1, "kraken", h18 - 600, 100.0), (h18 - 600, 1, "coinbase", h18 - 600, 100.2),
            (h18 + 200, 1, "kraken", h18 - 500, 100.4), (h18 + 200, 1, "coinbase", h18 + 100, 100.6),
            (h18 + 3_600_000, 1, "kraken", h18 + 3_600_000, 101.0)]
    with gzip.open(quotes_dir / f"{h18 - 600}-000000.tsv.gz", "wt") as fh:
        fh.write("".join("\t".join(map(str, r)) + "\n" for r in rows))
    batches, ordered = [], []
    read = quotes.stream(log, h18 + 3_600_000, lambda qs, ix: batches.append((qs, ix)),
                         lambda qs, ix: ordered.extend(zip(qs, ix)))
    # The 19:00 command is past the end. The quote with the timestamp 17:59:59.5 goes with its own hour, and the
    # stream feeds it once the log passes into the hour of 18:00. Every quote carries the index that the log held at
    # its command.
    assert read == 4
    assert [[q[3] for q in qs] for qs, _ in batches] == [[h18 - 600, h18 - 600, h18 - 500], [h18 + 100]]
    assert [q for q, _ in ordered] == rows[:4]
    assert [i for _, i in ordered][1:] == pytest.approx(quotes.logged_indices(rows[:4])[1:])
    assert [i for _, ix in batches for i in ix][1:] == pytest.approx([100.1, 100.3, 100.5])


def test_an_hour_the_recording_missed_counts_as_no_view(tmp_path):
    import gzip

    # The vantage point recorded hours 17 and 19 but nothing in hour 18. A quote of hour 18 has no view. A quote of
    # hour 20 is after the recording, so the vantage point does not count it.
    for hour in ("2026121417", "2026121419"):
        with gzip.open(tmp_path / f"kraken-{hour}.txt.gz", "wt") as fh:
            fh.write("")
    h18, h20 = 1_797_267_600_000 + 3_600_000, 1_797_267_600_000 + 3 * 3_600_000
    qs = [(h18 + 100, 1, "kraken", h18, 101.0), (h20 + 100, 1, "kraken", h20, 101.0)]
    _, counts = quotes.compare(qs, {"here": tmp_path})
    assert list(counts[("here", "BTC", "kraken", "2026121418")][:3]) == [1, 0, 1]
    assert ("here", "BTC", "kraken", "2026121420") not in counts


class _Refs(dict):
    """A references file's arrays, as `np.load` gives them."""

    @property
    def files(self):
        return list(self)


def test_a_five_minute_gap_is_a_halt_left_out_of_the_honest_distances():
    bins = references.BINS
    # Coinbase's SOL-USD hour 16 has a halt, which is a gap of 300 s. Hour 15 has a quiet gap of 299 s.
    refs = _Refs(gap_keys=np.array(["SOL-USD|coinbase|h15", "SOL-USD|coinbase|h16", "SOL-USD|kraken|h16"]),
                 gaps=np.array([299_000, 300_000, 20_000]),
                 keys=np.array(["SOL|coinbase|trades±30s|h15", "SOL|coinbase|trades±30s|h16",
                                "SOL|kraken|trades±30s|h16", "SOL|kraken|candle 1m|h16"]),
                 hist=np.zeros((4, len(bins) - 1), dtype=np.int64))
    for row, bps in ((0, 2.0), (1, 14.9), (2, 5.0), (3, 30.0)):
        refs["hist"][row][int(np.searchsorted(bins, bps, side="right")) - 1] = 1
    assert tolerance.halt_hours(refs) == {("SOL-USD", "coinbase", "h16")}
    # The halt's hour is left out of Coinbase's distances. Kraken's distances in the same hour stay. A candle rule
    # is not a trade rule, so it does not appear.
    assert tolerance.outside_halts(refs, bins) == {"trades±30s": {"SOL|coinbase": 2.01, "SOL|kraken": 5.01}}
    gaps = {(g["market"], g["venue"]): g for g in tolerance.trade_gaps(refs)}
    assert gaps[("SOL-USD", "coinbase")]["longest_s"] == 300.0
    assert gaps[("SOL-USD", "coinbase")]["longest_outside_halts_s"] == 299.0


def test_statistics_with_no_strata_hold_the_pooled_bound_for_every_hour():
    import run

    a = {"strata": {}, "applied": {}, "headroom_bps": 0.9, "mean_bps": 0.0, "sd_bps": 1.0}
    assert run.stratum_tests(a, [0.5, 0.3, 0.15, 0.04, 0.01]) == [("all", 1.0, a, 0.9)]


def test_the_room_is_kept_by_band_of_hours():
    # There are three BTC hours. One is calm, one is in the top 1% of the year's volatility, and one has no
    # volatility.
    room = {("BTC", "kraken", "trades±30s", "h1"): np.array([1, 0, 2]),
            ("BTC", "kraken", "trades±30s", "h2"): np.array([0, 3, 0]),
            ("BTC", "kraken", "trades±30s", "h3"): np.array([5, 0, 0])}
    vol = {("BTC", "h1"): 0.001, ("BTC", "h2"): 0.03}
    bands = references.room_by_band(room, vol)
    assert list(bands[("BTC", "kraken", "trades±30s", "all")]) == [6, 3, 2]
    assert list(bands[("BTC", "kraken", "trades±30s", "calm")]) == [1, 0, 2]
    assert list(bands[("BTC", "kraken", "trades±30s", "top 1%")]) == [0, 3, 0]


def test_a_fetched_hour_with_no_trade_leaves_every_window_empty(tmp_path):
    import gzip

    path = tmp_path / "history" / "kraken" / "SOL-USD" / "2026121417.jsonl.gz"
    path.parent.mkdir(parents=True)
    with gzip.open(path, "wt") as fh:
        fh.write("")
    t = 1_797_267_605_000
    _, _, counts, _, _ = references.compare([(t, 3, "kraken", t, 150.0)], tmp_path)
    assert list(counts[("SOL", "kraken", "trades±10s", "2026121417")]) == [1, 1]
    # An hour that is not fetched gives no answer at all.
    _, _, counts, _, _ = references.compare([(t + 3_600_000, 3, "kraken", t + 3_600_000, 150.0)], tmp_path)
    assert not counts


def test_a_truncated_member_keeps_its_whole_lines_and_the_next_member(tmp_path):
    import gzip

    whole = gzip.compress(b"B BTC 1 1000 99 101\nB BTC 2 1500 99 103\n")
    # The cut member has no trailer, as a recorder that was killed in the middle of an hour leaves it.
    cut = whole[: len(whole) - 12]
    after = gzip.compress(b"B BTC 3 2000 100 102\n")
    path = tmp_path / "kraken-2026121417.txt.gz"
    path.write_bytes(cut + after)
    lines = list(quotes.gzip_lines(path))
    assert lines[-1] == "B BTC 3 2000 100 102" and "B BTC 1 1000 99 101" in lines


def test_ranges_match_a_direct_scan():
    rng = np.random.default_rng(7)
    prices = rng.uniform(90, 110, 300)
    a = rng.integers(0, 299, 500)
    b = a + rng.integers(1, 40, 500)
    b = np.minimum(b, 300)
    lo, hi, mean = references.Ranges(prices).query(a, b)
    assert np.allclose(lo, [prices[i:j].min() for i, j in zip(a, b)])
    assert np.allclose(hi, [prices[i:j].max() for i, j in zip(a, b)])
    assert np.allclose(mean, [prices[i:j].mean() for i, j in zip(a, b)])


def test_the_references_on_a_hand_case(tmp_path):
    import gzip

    hour_ms = 1_797_267_600_000
    path = tmp_path / "history" / "kraken" / "BTC-USD" / "2026121417.jsonl.gz"
    path.parent.mkdir(parents=True)
    with gzip.open(path, "wt") as fh:
        fh.write("\n".join(json.dumps(r) for r in [[hour_ms + 1000, 100.0, 1], [hour_ms + 1500, 101.0, 1]]))
    # One quote is inside the trades' range, one is 1 bp above it, and one has no trade within 10 s.
    qs = [(0, 1, "kraken", hour_ms + 1200, 100.5), (0, 1, "kraken", hour_ms + 1400, 101.0101),
          (0, 1, "kraken", hour_ms + 30_000, 100.0)]
    hist, room, counts, bias, vol = references.compare(qs, tmp_path)
    k = ("BTC", "kraken", "trades±2s", "2026121417")
    assert list(counts[k]) == [3, 1]
    outside = np.repeat(references.BINS[:-1], hist[k])
    assert list(outside) == [0.0, pytest.approx(1.0, abs=0.011)]  # The bin of width 0.01 bp that holds 0.9999 bps.


def test_a_challenge_due_in_a_sequencer_outage_lands_when_it_ends():
    # With no outage, each attack lands after its detection and posting, which take about 10 s.
    setup = quiet_setup(poll_s=1e-9, stream_s=1e-9, post_s=10, post_sigma=0.0)
    landings, _ = window.simulate(setup, None, 1, 50, seed=3)
    assert np.allclose(landings, 10, atol=0.01)
    # A sequencer outage from 1,000 s to 4,600 s holds a challenge that is due at 1,005 s until the outage ends.
    blind = window.Down([])
    sequencer = window.Down([(1000, 4600)])
    ready = window.ready_at(blind, 995, setup, detect_s=0, post_s=10, jammed_post_s=10, congestion=window.Down([]))
    assert sequencer.up_from(ready) - 995 == 3605


def test_attacks_timed_to_outages_start_at_them():
    setup = quiet_setup(provider=window.Outages(50, window.lognormal(600, 0)))
    _, times = window.simulate(setup, None, 10, 10, seed=4, timing="provider_outage")
    assert len(times) > 100
    setup = quiet_setup(data=window.Outages(50, window.lognormal(600, 0)))
    landings, times = window.simulate(setup, None, 10, 10, seed=4, timing="data_outage")
    # Every watcher is blind for the 600 s of the data outage from the attack, so each lands just after it ends.
    assert len(times) > 100 and np.all(landings >= 600)


def test_every_watcher_count_sees_the_same_random_attacks():
    one, n1 = window.provider_setups(1, "failover")
    two, n2 = window.provider_setups(2, "failover")
    _, t1 = window.simulate(window.Setup(one, n1), None, 50, 1000, seed=9)
    _, t2 = window.simulate(window.Setup(two, n2), None, 50, 1000, seed=9)
    assert np.array_equal(t1, t2)


def test_honest_delays_count_the_days_and_dollars_past_the_cap():
    d = window.honest_delays([10.0, 30.0, 60.0], vault=100.0, cap=0.25)
    assert d == {"days_bound": pytest.approx(2 / 3), "dollars_waiting": pytest.approx((5 + 35) / 100)}


def test_skimming_charges_each_market_its_skew():
    fills = skew.flow.daily_fills(1.0)
    rows = skew.skim_per_day({"crypto": 2.0, "BTC-USD": 1.0}, 1.0)
    expected = sum(n * (1.0 if s == "BTC-USD" else 2.0) / 10_000 for s, n in fills.items() if s in ("BTC-USD", "ETH-USD", "SOL-USD"))
    assert rows["crypto"] == pytest.approx(expected) and rows["fx"] == 0.0


def test_gzip_members_after_a_whole_one_are_read_from_its_end(tmp_path):
    import gzip
    import random

    rng = random.Random(1)
    first = "".join(f"B BTC {i} {1_797_267_600_000 + i} {rng.random():.6f} 2\n" for i in range(3000)).encode()
    second = b"B BTC 1 1797267700000 100 102\n"
    path = tmp_path / "kraken-2026121417.txt.gz"
    path.write_bytes(gzip.compress(first) + gzip.compress(second))
    lines = list(quotes.gzip_lines(path))
    assert len(gzip.compress(first)) > 4096 and len(lines) == 3001 and lines[-1] == second.decode().strip()


# The publication probe.

def test_the_probes_prefix_is_the_one_the_engine_computes_over_the_samples_commands():
    import gzip
    import hashlib
    import importlib.util

    root = Path(__file__).resolve().parents[1]
    spec = importlib.util.spec_from_file_location("measure", root / "chain" / "measure.py")
    measure = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(measure)
    from fetch import log_sample

    vector = json.loads((Path(__file__).parent / "command_vector.json").read_text())
    entries = [line.rstrip(b"\n") for line in gzip.open(root / "data" / "derived" / "log_entries.jsonl.gz", "rb")]
    assert len(entries) == vector["count"]
    # Each entry is the bytes of a `CommandEntry`, as the engine's identity hashes it, without the log line's
    # envelope.
    assert all(e.startswith(b'{"seq":') for e in entries)
    assert log_sample.canonical(b'{"entry":"command","seq":7}\n') == b'{"seq":7}'
    start = hashlib.sha256(b"start").digest()
    for i in (1, 3, len(entries)):
        key = "prefix_after_all" if i == len(entries) else f"prefix_after_{i}"
        assert "0x" + measure.prefix_over(start, entries[:i]).hex() == vector[key]
    identities = ["0x" + hashlib.sha256(b"engine.log.command.v1" + e).hexdigest() for e in entries[:3]]
    assert identities == vector["identities"]
    # A line without the log line's envelope is not a log line, so `canonical` rejects it.
    with pytest.raises(ValueError):
        log_sample.canonical(b'{"seq":7}')


def test_a_sample_is_consecutive_commands_without_their_envelope(tmp_path):
    import gzip

    from fetch import log_sample

    segment = tmp_path / "000000.jsonl"
    lines = [b'{"entry":"command","seq":%d,"ts":1}\n' % n for n in (5, 6, 7, 9)]
    segment.write_bytes(lines[0] + b'{"entry":"mac","seq":0}\n' + lines[1] + lines[2] + lines[3])
    assert log_sample.sample(segment, 6, 2) == [b'{"seq":6,"ts":1}', b'{"seq":7,"ts":1}']
    with pytest.raises(ValueError, match="missing"):
        log_sample.sample(segment, 7, 3)
    with pytest.raises(ValueError, match="not 2"):
        log_sample.sample(segment, 9, 2)
    # The same sample gives the same bytes.
    a, b = tmp_path / "a.gz", tmp_path / "b.gz"
    log_sample.write([b"x", b"y"], a)
    log_sample.write([b"x", b"y"], b)
    assert a.read_bytes() == b.read_bytes() and gzip.decompress(a.read_bytes()) == b"x\ny\n"

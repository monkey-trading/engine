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


def quiet_setup(**changes):
    none = window.Outages(0, window.lognormal(1, 0))
    return window.Setup((window.Watcher((0,)),), 1, poll_s=10, grace_s=0, commands_per_s=100, replay_per_s=1100,
                        host=none, provider=none, sequencer=none, congestion=none, **changes)


def test_a_blind_watcher_replays_from_when_it_went_blind():
    # Blind from 0 to 1,000 s, an attack at 990 s: the log from 0 to 990 s, at 100 commands a second, replays at
    # 1,100 a second (90 s) once the watcher is back, then 10 s of detection and 5 of posting.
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
    # Blind from 505 to 700 s, before it lands: it starts over at 700 s, with nothing to replay, since it had read
    # the log past the checkpoint before it went blind.
    again = window.ready_at(window.Down([(505, 700)]), 500, quiet_setup(), detect_s=10, post_s=5, jammed_post_s=60,
                            congestion=window.Down([]))
    assert again == 715


def test_a_shared_data_outage_blinds_every_watcher():
    landings, _ = window.simulate(quiet_setup(data=window.Outages(1000, window.lognormal(3600, 0))), None, 1, 2000, 1)
    # A thousand hour-long outages a year cover about a tenth of it: some attacks wait out an outage.
    assert (landings > 600).mean() > 0.01
    clear, _ = window.simulate(quiet_setup(), None, 1, 2000, 1)
    assert (clear < 60).all()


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


def test_the_longest_hold_is_searched_over_every_count():
    kinds = [holds.Kind("availability", 5_000.0, 54.0), holds.Kind("price", 100_000.0, 86_400.0, 0.5),
             holds.Kind("replay", 50_000.0, 54_240.0)]
    held, spent, count = holds.bought_hold(kinds, 1_000_000.0)
    # Taking the cheapest hold-hour next would buy replay first and hold 93.2 hours; three price challenges
    # ($700k) and two replay ($150k) hold 102.1 hours, and four availability holds fit in what is left.
    assert count == {"availability": 4, "price": 3, "replay": 2}
    assert held == 4 * 54 + 3 * 86_400 + 2 * 54_240 and spent == 20_000 + 700_000 + 150_000 + 55_000
    # Against every count tried by hand.
    best = max((a * 54 + p * 86_400 + r * 54_240, -(holds.cumulative_costs(kinds[0], 1e6, False, math.inf)[a]
                + holds.cumulative_costs(kinds[1], 1e6, False, math.inf)[p]
                + holds.cumulative_costs(kinds[2], 1e6, False, math.inf)[r]))
               for a in range(6) for p in range(4) for r in range(5)
               if holds.cumulative_costs(kinds[0], 1e6, False, math.inf)[a]
               + holds.cumulative_costs(kinds[1], 1e6, False, math.inf)[p]
               + holds.cumulative_costs(kinds[2], 1e6, False, math.inf)[r] <= 1e6)
    assert held == best[0]


def test_a_capped_multiple_and_inconclusive_votes_cheapen_holds():
    price = holds.Kind("price", 100.0, 10.0, forfeit_inconclusive=0.2)
    costs = holds.cumulative_costs(price, 100.0, inconclusive=True, max_multiple=2)
    # 20, then 40 a challenge: 20 + 40 + 40 = 100 for three holds.
    assert list(costs) == [0.0, 20.0, 60.0, 100.0]
    assert holds.inflation_cost(price, 8) == 700.0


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
    # $5M against $10M of depth: the price rises by half, the average by a quarter, a $1.25M premium; and half of the
    # $5M is lost in the crash.
    assert vote.buy_cost(0.05, e, crash=0.5) == pytest.approx(1.25e6 + 2.5e6)


def test_the_owners_majority_sets_the_stake_to_buy():
    # The owner's 51% and a tenth of the rest vote: blocking needs new stake past that 55.9%.
    e = vote.Electorate(1e8, 0.51, 0.1, depth=1e8)
    assert vote.weight_to_block(e, vote.Rules()) == pytest.approx(0.559)
    needed = vote.staked_value_needed(75.86e6, e, vote.Rules(), crash=0.5, internalised=True)
    # 0.559 S (0.559 / 2 + 0.5) = 75.86M.
    assert needed == pytest.approx(75.86e6 / (0.559 * (0.559 / 2 + 0.5)), rel=1e-6)


def test_a_switched_voter_counts_twice():
    # No trusted stake and 30% honest turnout: switching 15% of stake leaves 15% a side, and the challenge fails.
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


def test_stress_level_2_charges_its_minimum_and_four_times_the_size_spread():
    assert skew.stress_spread_bps(2.0, 0) == 2.0
    assert skew.stress_spread_bps(2.0, 1) == 2 + 2 * 2.0
    assert skew.stress_spread_bps(2.0, 2) == 10 + 4 * 2.0
    # BTC-USD's and SOL-USD's first band of 2 bps costs 18 a fill at level 2: a 17.9 bps skew earns nothing.
    assert skew.round_trips_per_day({"crypto": 17.9}, nav=30_500_000, stressed=True)["crypto"] == 0.0
    assert skew.round_trips_per_day({"crypto": 18.1}, nav=30_500_000, stressed=True)["crypto"] > 0.0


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
    v3 = chain.checkpoint_gas(f, post, hybrid=True, v3=True)
    extra = chain.MLDSA_CALLDATA_BYTES + chain.V3_EXTRA_CALLDATA_BYTES
    assert v3["calldata_bytes"] == 324 + extra
    assert v3["execution_gas"] == pytest.approx(160_000 + 16 * extra + (1_811_340 - 137_726) + 4 * 22_500)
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


def test_the_proposal_takes_the_rule_leaving_the_least_room():
    rows = [
        {"rule": "trades±1s", "hours": "all", "quotes": 100, "empty_share": 0.2, "largest_outside": 1.0, "median_room": 0.5},
        {"rule": "trades±5s", "hours": "all", "quotes": 100, "empty_share": 0.005, "largest_outside": 3.2, "median_room": 1.0},
        {"rule": "candle 1m", "hours": "all", "quotes": 100, "empty_share": 0.0, "largest_outside": 0.5, "median_room": 9.0},
    ]
    assert tolerance.propose(rows) == {"crypto": 4.0, "crypto_rule": "trades±5s", "crypto_room_bps": 5.0}


# The observers and the references.

def test_the_logged_index_keeps_the_later_stamped_quote():
    qs = [(1000, 1, "coinbase", 990, 100.0), (1001, 1, "kraken", 995, 101.0),
          (1002, 1, "coinbase", 980, 99.0), (1003, 1, "coinbase", 1010, 102.0)]
    # An older Coinbase quote is not stored; one stamped ahead counts at the sequenced time.
    assert quotes.logged_indices(qs)[1:] == [100.5, 100.5, 101.5]
    assert math.isnan(quotes.logged_indices(qs)[0])


def test_a_freshness_line_carries_the_mid_before_it(tmp_path):
    import gzip

    t = 1_797_267_600_000
    with gzip.open(tmp_path / "kraken-2026121417.txt.gz", "wt") as fh:
        fh.write(f"B BTC 1 {t + 1000} 99 101\nK BTC 2 {t + 2000}\nB BTC 3 {t + 2500} 100 102\nK BTC 4 {t + 3600}\n"
                 "B BTC 5 12345678901234567890 1 2\n")  # a garbled stamp is skipped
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
    assert proposal["challenge_window"]["young_checkpoint_cap_bps"] / 10_000 in run.CAPS
    assert proposal["price_vote"]["quorum_bps"] == 2000 and proposal["price_vote"]["slash_bps"] == 1000


def test_the_proposal_matches_the_tolerances_and_watchers_the_stages_give():
    import tomllib
    from pathlib import Path

    results = Path(__file__).resolve().parents[1] / "results"
    proposal = tomllib.loads((results / "proposal.toml").read_text())
    summary = json.loads((results / "tolerance.json").read_text())
    rule = summary["proposal"]["crypto_rule"]
    assert proposal["price_tolerance"]["reference_window"] == int(rule.removeprefix("trades±").removesuffix("s")) * 1000
    assert proposal["price_tolerance"]["crypto"] == summary["proposal"]["crypto"]
    bounds = {f"{s}-USD": round(a["catches_bps"], 2) for s, a in summary["aggregate"]["launch"].items()}
    assert proposal["price_fill_test"]["bound_bps"] == bounds
    assert proposal["price_fill_test"]["z"] == round(tolerance.z_for(tolerance.FALSE_FAILURES_PER_YEAR), 2)
    capital = json.loads((results / "watchers.json").read_text())["bond_capital"]["after inflation"]
    assert float(proposal["watchers"]["operator_challenge_capital"]) == capital


def test_the_fill_test_bound_from_honest_hours():
    keys = np.array(["BTC|trades±10s|h1", "BTC|trades±10s|h2", "BTC|trades±2s|h1"])
    # Two hours of 100 stamps: distances of mean 0 and sd 1 bp, direction-signed means 0.1 and 0.3 bps.
    fills = np.array([[100, 0, 100, 10, 100], [100, 0, 100, 30, 100], [100, 50, 100, 0, 100]], dtype=float)
    a = tolerance.aggregate({"fill_keys": keys, "fills": fills})["BTC"]
    assert a["hours"] == 2 and a["hourly_mean_bps"] == pytest.approx(0.2)
    spread = np.std([0.1, 0.3], ddof=1)
    sampling = 1.0 / math.sqrt(a["independent_fills"])
    assert a["catches_bps"] == pytest.approx(0.2 + tolerance.z_for(1.0) * math.sqrt(spread**2 + sampling**2))
    # One false failure a year across three markets' 26,280 hours is a one-sided p of 3.8e-5.
    assert tolerance.z_for(1.0) == pytest.approx(3.96, abs=0.01)


def test_the_fill_test_signs_the_index_by_the_move_before(tmp_path):
    import gzip

    # BTC-USD trades at 100 on both venues; the logged index rises from 100 to 100.1 over 6 s.
    for venue in ("coinbase", "kraken"):
        path = tmp_path / "history" / venue / "BTC-USD" / "2026121417.jsonl.gz"
        path.parent.mkdir(parents=True)
        with gzip.open(path, "wt") as fh:
            fh.write("\n".join(json.dumps([ms, 100.0, 1.0]) for ms in range(1_797_267_600_000, 1_797_267_620_000, 500)))
    t0 = 1_797_267_605_000
    qs = [(t0, 1, "coinbase", t0, 100.0), (t0, 1, "kraken", t0, 100.0),
          (t0 + 6000, 1, "coinbase", t0 + 6000, 100.1), (t0 + 6000, 1, "kraken", t0 + 6000, 100.1)]
    stats = references.fill_test(qs, quotes.logged_indices(qs), tmp_path)
    n, s, ss, signed, _ = stats[("BTC", "trades±10s", "2026121417")]
    # The first index has none 5 s before it; the second is 10 bps above the trades and rose, so it counts +10.
    assert n == 1 and signed == pytest.approx(0.1 / 100 * 1e4)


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
    # The Kraken quote matches its book exactly; the later one is 9 s past Kraken's newest book: no view.
    assert list(counts[k][:3]) == [2, 1, 1]
    c = ("here", "BTC", "coinbase", "2026121417")
    assert counts[c][0] == 1 and counts[c][3] == round(0.1 / 101.0 * 1e4 * 1e4)
    # Both sources fresh at the first command: the logged index (101 + 101.1) / 2 against the observer's 101.
    i = ("here", "BTC", "index", "2026121417")
    assert counts[i][0] >= 1


def test_a_truncated_member_keeps_its_whole_lines_and_the_next_member(tmp_path):
    import gzip

    whole = gzip.compress(b"B BTC 1 1000 99 101\nB BTC 2 1500 99 103\n")
    cut = whole[: len(whole) - 12]  # no trailer, as a recorder killed mid-hour leaves it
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
    # One quote inside the trades' range, one 1 bp above it, one with no trade within 10 s.
    qs = [(0, 1, "kraken", hour_ms + 1200, 100.5), (0, 1, "kraken", hour_ms + 1400, 101.0101),
          (0, 1, "kraken", hour_ms + 30_000, 100.0)]
    hist, room, counts, bias, vol = references.compare(qs, tmp_path)
    k = ("BTC", "kraken", "trades±2s", "2026121417")
    assert list(counts[k]) == [3, 1]
    outside = np.repeat(references.BINS[:-1], hist[k])
    assert list(outside) == [0.0, pytest.approx(1.0, abs=0.011)]  # the 0.01 bp bin holding 0.9999 bps

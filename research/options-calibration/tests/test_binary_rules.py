import math

import numpy as np
import pytest

from opts import binproposal as P
from opts import stage_ladder as L
from opts import stage_window as W


def test_rungs_cover_the_half_width_at_the_rounded_step():
    assert L.rungs_each_side(2.0, 100.0, 100.0) == 2
    assert L.rungs_each_side(2.0, 150.0, 100.0) == 2  # 300 covers 200
    assert L.rungs_each_side(2.0, 60.0, 100.0) == 4  # 240 covers 200
    assert L.rungs_each_side(0.1, 500.0, 100.0) == 1


def test_price_step_at_the_money_is_the_normal_mass_in_one_rung():
    assert L.price_step_at_the_money(0.5) == pytest.approx(0.1974, abs=1e-3)
    assert L.price_step_at_the_money(0.25) < L.price_step_at_the_money(0.5) < L.price_step_at_the_money(1.0)


def test_outside_share_counts_both_sides():
    z = np.array([-3.0, -1.0, 0.0, 1.0, 2.5])
    assert L.outside_share(z, 2.0) == pytest.approx(0.4)
    assert L.outside_share(z, 0.0) == 1.0


def test_attack_cost_takes_the_cheaper_of_one_venue_or_both():
    books = []
    for venue, scale in (("coinbase", 1.0), ("kraken", 2.0)):
        for d, c in ((2, 10.0), (10, 100.0), (20, 400.0)):
            books.append({"currency": "BTC", "venue": venue, "depth_bps": d, "sweep_cost_min": c * scale})
    a = W.attack_cost(books, {"BTC": 5.0, "ETH": 5.0})["BTC"]
    # both venues at 5 bps: coinbase 10 + 3*(90/8)=43.75 -> interp(5)=10+ (3/8)*90=43.75; kraken twice that
    assert a["both_venues"] == pytest.approx(43.75 + 87.5)
    # one venue at 10 bps: coinbase 100
    assert a["one_venue"] == pytest.approx(100.0)
    assert a["cheapest"] == min(a["one_venue"], a["both_venues"])
    assert "ETH" not in W.attack_cost(books, {"BTC": 5.0, "ETH": 5.0})  # no book for it
    assert list(W.attack_cost(books, {"BTC": 5.0})) == ["BTC"]


def test_daily_and_weekly_windows_follow_the_option_series():
    assert P.pick_window("daily", 500.0) == 30 and P.pick_window("weekly", 5000.0) == 30


def test_hourly_window_is_the_shortest_that_holds_a_bad_quote_to_a_quarter_rung():
    # 12.5 bps over the window must be at most a quarter of the spacing: 25 bps of spacing allows 6.25 bps, so 2 minutes
    assert P.pick_window("hourly", 25.0) == 2
    assert P.pick_window("hourly", 22.0) == 5  # 6.25 > 5.5; 5 minutes gives 2.5
    assert P.pick_window("hourly", 100.0) == 1
    assert P.pick_window("hourly", 1.0) == 10  # none holds it: the longest within a sixth of the hour


def test_bad_quote_shift_is_half_the_divergence_over_the_window():
    assert P.bad_quote_shift_bps(1) == pytest.approx(12.5)
    assert P.bad_quote_shift_bps(5) == pytest.approx(2.5)


def test_cutoff_is_no_shorter_than_the_window_and_meets_the_spread():
    spreads = {1: 0.09, 2: 0.07, 5: 0.045, 10: 0.03, 15: 0.02}
    assert P.pick_cutoff(2, spreads) == 5
    assert P.pick_cutoff(10, spreads) == 10
    assert P.pick_cutoff(2, {1: 0.2, 5: 0.1}) == 5  # nothing meets it: the longest listed


def test_base_spread_covers_twice_the_largest_edge_inside_the_floors():
    rows = [{"k": 0.5, "up": 0.30, "down": 0.31, "normal_one_side": 0.3085}, {"k": 0.75, "up": 0.2453, "down": 0.2, "normal_one_side": 0.2266},
            {"k": 1.0, "up": 0.17, "down": 0.16, "normal_one_side": 0.1587},  # from here the floors price it
            {"k": 3.0, "up": 0.02, "down": 0.0, "normal_one_side": 0.00135}]
    assert P.base_spread(rows) == pytest.approx(0.01)  # the sides' mean is 0.2227 against 0.2266: 0.0039, twice it is under a cent
    wide = [{"k": 0.5, "up": 0.34, "down": 0.34, "normal_one_side": 0.3085}]
    assert P.base_spread(wide) == pytest.approx(0.065)  # 0.0315 -> 0.063 up to the 0.005 grid
    drift = [{"k": 0.25, "up": 0.43, "down": 0.37, "normal_one_side": 0.4013}]
    assert P.base_spread(drift) == P.BASE_SPREAD_FLOOR  # a drift that lifts one side and lowers the other is not priced


def test_payout_ceiling_and_cap_units():
    assert P.payout_ceiling(2_349.9) == 2300.0
    assert P.payout_ceiling(2_349.9, window_min=5) == 11_700.0
    assert P.tenth_bps(0.000123456) == 12
    assert P.bps(0.0225) == 225


def test_toml_round_trips_the_numbers_it_was_given():
    import tomllib

    exp = {"window_min": 10, "cutoff_min": 10, "vol_ratio": 0.8, "alpha": 0.5, "half_width_sd": 2.0, "base_spread": 0.02,
           "cap_strike_tenth_bps": 5, "cap_expiry_tenth_bps": 10, "payout_ceiling_usdc": 2300.0}
    u = {"lag_tenth_bps": 17, "level_floor_pts": 20.0, "level_ceiling_pts": 200.0, "step_minute_pts": 1.0, "step_hour_pts": 8.0,
         "staleness_ms": 300_000, "hour_factor": [1.0] * 24, "tail_floors": {h: {"up": [(1.0, 0.1)], "down": [(1.0, 0.12)]} for h, _ in P.HORIZON_UP_TO_MS}, "expiries": {k: exp for k in P.KINDS}}
    doc = tomllib.loads(P.toml({"tick": 0.001, "underlyings": {"BTC": u, "ETH": u}}))["genesis"]["params"]["binaries"]
    assert doc["price_tick_bps"] == 10
    b = doc["underlyings"][0]
    assert b["symbol"] == "BTC-USD" and b["atm_vol_floor_bps"] == 2000 and len(b["hour_factor_bps"]) == 24
    assert len(doc["underlyings"]) == 2
    assert doc["underlyings"][0]["tail_floors"][0]["down_bps"] == [[10000, 1200]]
    assert math.isclose(P.bps(0.8), 8000)


def test_a_negative_skew_raises_the_yes_price_by_vega_times_the_slope():
    # P = N(d2) - vega * dsigma/dK: at the money the slope term is phi(0) * skew / atm, 4 vol points a deviation on 40 points
    d = L.slope_effect(40.0, -4.0, 0.0, 24.0, [-1.0, 0.0, 1.0])
    assert d[1] == pytest.approx(0.3989 * 4.0 / 40.0, rel=0.02)
    assert abs(d[0]) < 0.01 and abs(d[2]) < 0.01  # away from the money the lower level and the slope term nearly offset
    assert np.allclose(L.slope_effect(40.0, 0.0, 0.0, 24.0, [-1.0, 1.0]), 0.0)


def test_history_price_reads_the_side_of_the_strike():
    tails = [{"k": 1.0, "up": 0.17, "down": 0.16}, {"k": 2.0, "up": 0.06, "down": 0.05}]
    assert L.history_price(tails, 1.0) == 0.17
    assert L.history_price(tails, -2.0) == pytest.approx(0.95)
    assert L.history_price(tails, 3.0) is None

"""These tests check the rules behind the binary proposal.

They cover the ladder's rungs and steps, the order book sweep, the settlement window, the cut-off and the base spread.
They also cover the payout ceilings, the proposal's format and the band of prices over which the rules hold. The rules
are in `opts.stage_ladder`, `opts.stage_window`, `opts.binproposal`, `opts.stage_binrules` and `opts.binary`.
"""

import math

import numpy as np
import pytest

from opts import binary as B
from opts import binproposal as P
from opts import stage_ladder as L
from opts import stage_window as W


def test_rungs_cover_the_half_width_at_the_rounded_step():
    # `exp(0.4) - 1` is 0.49 of 1,000, which is 4.9 steps and rounds up to 5, and one more.
    assert L.rungs_each_side(2.0, 100.0, 1000.0, 0.2) == 6
    assert L.rungs_each_side(0.1, 500.0, 1000.0, 0.01) == 2
    assert L.rungs_each_side(2.0, 100.0, 1000.0, 0.2) > L.rungs_each_side(2.0, 100.0, 1000.0, 0.1)


def test_price_step_at_the_money_is_the_normal_mass_in_one_rung():
    assert L.price_step_at_the_money(0.5) == pytest.approx(0.1974, abs=1e-3)
    assert L.price_step_at_the_money(0.25) < L.price_step_at_the_money(0.5) < L.price_step_at_the_money(1.0)


def test_outside_share_counts_both_sides():
    z = np.array([-3.0, -1.0, 0.0, 1.0, 2.5])
    assert L.outside_share(z, 2.0) == pytest.approx(0.4)
    assert L.outside_share(z, 0.0) == 1.0


def test_a_push_is_swept_to_its_own_depth_in_the_thinnest_snapshot_and_one_venue_obeys_the_divergence_limit(tmp_path, monkeypatch):
    import gzip

    monkeypatch.setattr(W.W, "RAW", tmp_path)

    # The book has asks and bids at 1 and 11 basis points of 100. The first level holds `depth` contracts, and the
    # second holds ten times as many.
    def book(venue, stamp, depth):
        d = tmp_path / "depth" / venue / "BTC-USD"
        d.mkdir(parents=True, exist_ok=True)
        with gzip.open(d / f"{stamp}.csv.gz", "wt") as fh:
            fh.write("side,price,size\n")
            fh.write(f"b,99.99,{depth}\nb,99.89,{10 * depth}\na,100.01,{depth}\na,100.11,{10 * depth}\n")

    for venue, scale in (("coinbase", 1.0), ("kraken", 2.0)):
        book(venue, "20261202T000000", 5.0 * scale)
        # This snapshot is the thinner one.
        book(venue, "20261202T001500", 1.0 * scale)
    # Pushing both venues by 1.5 basis points of 100 reaches their first level only, at 1 basis point. It costs 0.01 a
    # contract there and back, for the thin snapshot's 1 and 2 contracts.
    got = W.push_costs("BTC", 1.5, 25.0)
    assert got["both_venues"] == pytest.approx(2 * 0.01 * 1.0 + 2 * 0.01 * 2.0)
    # Pushing one venue by 3 basis points reaches the same level, and the cost is the cheaper venue's contract.
    assert got["one_venue"] == pytest.approx(2 * 0.01 * 1.0) and got["cheapest"] == got["one_venue"]
    # A push of 12 basis points on one venue reaches both levels, at 1 and 11 basis points. It costs the slippage of
    # each level against the mid.
    far = W.push_costs("BTC", 6.0, 25.0)
    assert far["one_venue"] == pytest.approx(2 * (0.01 * 1.0 + 0.11 * 10.0))
    # When twice the shift is past the divergence limit, the engine would stop pricing, so only both venues can make
    # the push.
    limited = W.push_costs("BTC", 6.0, 10.0)
    assert limited["one_venue"] is None and limited["cheapest"] == limited["both_venues"]


def test_daily_and_weekly_windows_follow_the_option_series():
    assert P.pick_window("daily", 500.0) == 30 and P.pick_window("weekly", 5000.0) == 30


def test_hourly_window_is_the_shortest_that_holds_a_bad_quote_to_a_quarter_rung():
    # A bad quote moves the average by 12.5 basis points divided by the window in minutes. That must be at most a
    # quarter of the spacing. A spacing of 25 basis points allows 6.25 basis points, so the window is 2 minutes.
    assert P.pick_window("hourly", 25.0) == 2
    # A spacing of 22 basis points allows 5.5. A window of 2 minutes gives 6.25, which is too much, and 5 minutes
    # gives 2.5.
    assert P.pick_window("hourly", 22.0) == 5
    assert P.pick_window("hourly", 100.0) == 1
    # No window holds the bad quote to the limit, so the result is the longest window within a sixth of the hour.
    assert P.pick_window("hourly", 1.0) == 10


def test_bad_quote_shift_is_half_the_divergence_over_the_window():
    assert P.bad_quote_shift_bps(1) == pytest.approx(12.5)
    assert P.bad_quote_shift_bps(5) == pytest.approx(2.5)


def test_cutoff_is_no_shorter_than_the_window_and_meets_the_spread():
    spreads = {1: 0.30, 2: 0.14, 5: 0.09, 10: 0.06, 15: 0.04}
    assert P.pick_cutoff(2, spreads) == 5
    assert P.pick_cutoff(10, spreads) == 10
    # No cut-off meets the spread, so the result is the longest one listed.
    assert P.pick_cutoff(2, {1: 0.5, 5: 0.3}) == 5


def test_base_spread_covers_twice_the_largest_edge_inside_the_floors():
    rows = [{"k": 0.5, "up": 0.30, "down": 0.31, "normal_one_side": 0.3085}, {"k": 0.75, "up": 0.2453, "down": 0.2, "normal_one_side": 0.2266},
            # From here, at `k` of 1.0 and beyond, the floors price the bet.
            {"k": 1.0, "up": 0.17, "down": 0.16, "normal_one_side": 0.1587},
            {"k": 3.0, "up": 0.02, "down": 0.0, "normal_one_side": 0.00135}]
    # The mean of the two sides is 0.2227, against the normal's 0.2266. The gap is 0.0039, and twice it is under a cent.
    assert P.base_spread(rows) == pytest.approx(0.01)
    wide = [{"k": 0.5, "up": 0.34, "down": 0.34, "normal_one_side": 0.3085}]
    # The gap is 0.0315, and twice it is 0.063, which rounds up to 0.065 on the grid of 0.005.
    assert P.base_spread(wide) == pytest.approx(0.065)
    drift = [{"k": 0.25, "up": 0.43, "down": 0.37, "normal_one_side": 0.4013}]
    # A drift that lifts one side and lowers the other is not priced.
    assert P.base_spread(drift) == P.BASE_SPREAD_FLOOR


def test_payout_ceiling_and_cap_units():
    assert P.payout_ceiling(2_349.9) == 2300.0 and P.payout_ceiling(39.9, window_min=5) == 190.0
    assert P.payout_ceiling(315_512.0) == 310_000.0 and P.payout_ceiling(0.0) == 0.0
    assert P.tenth_bps(0.000123456) == 12
    assert P.bps(0.0225) == 225


def test_toml_round_trips_the_numbers_it_was_given():
    import tomllib

    exp = {"window_min": 10, "cutoff_min": 10, "alpha": 0.5, "half_width_sd": 2.0, "base_spread": 0.02,
           "cap_strike_tenth_bps": 5, "cap_expiry_tenth_bps": 10, "payout_ceiling_usdc": 2300.0}
    u = {"lag_tenth_bps": 17, "level_floor_pts": 20.0, "level_ceiling_pts": 200.0, "step_minute_pts": 1.0, "step_hour_pts": 8.0,
         "staleness_ms": 300_000, "hour_factor": [1.0] * 24, "vol_ratio": {"hourly": 0.6, "daily": 0.7, "weekly": 0.75},
         "tail_floors": {h: {"up": [(1.0, 0.1)], "down": [(1.0, 0.12)]} for h, _ in P.LIFE_KNOTS_MS}, "expiries": {k: exp for k in P.KINDS}}
    doc = tomllib.loads(P.toml({"tick": 0.001, "underlyings": {"BTC": u, "ETH": u}}))["genesis"]["params"]["binaries"]
    assert doc["price_tick_bps"] == 10
    b = doc["underlyings"][0]
    assert b["symbol"] == "BTC-USD" and b["atm_vol_floor_bps"] == 2000 and len(b["hour_factor_bps"]) == 24
    assert len(doc["underlyings"]) == 2
    assert doc["underlyings"][0]["tail_floors"][0]["down_bps"] == [[10000, 1200]]
    assert doc["underlyings"][0]["vol_ratio_by_life_bps"] == [[3_600_000, 6000], [86_400_000, 7000], [604_800_000, 7500]]
    assert math.isclose(P.bps(0.8), 8000)


def test_a_negative_skew_raises_the_yes_price_by_vega_times_the_slope():
    # The price is `N(d2) - vega * dsigma/dK`. At the money, the slope term is `phi(0) * skew / atm`, which is 4 vol
    # points a deviation on 40 points.
    d = L.slope_effect(40.0, -4.0, 0.0, 24.0, [-1.0, 0.0, 1.0])
    assert d[1] == pytest.approx(0.3989 * 4.0 / 40.0, rel=0.02)
    # Away from the money, the lower level and the slope term nearly offset each other.
    assert abs(d[0]) < 0.01 and abs(d[2]) < 0.01
    assert np.allclose(L.slope_effect(40.0, 0.0, 0.0, 24.0, [-1.0, 1.0]), 0.0)


def test_history_price_reads_the_side_of_the_strike():
    tails = [{"k": 1.0, "up": 0.17, "down": 0.16}, {"k": 2.0, "up": 0.06, "down": 0.05}]
    assert L.history_price(tails, 1.0) == 0.17
    assert L.history_price(tails, -2.0) == pytest.approx(0.95)
    assert L.history_price(tails, 3.0) is None


def test_the_rounded_ladder_covers_the_half_width_either_side_wherever_the_index_lies_in_a_step():
    for spot in (83_000.0, 83_017.0, 83_049.9, 83_099.9):
        sd = 0.0027
        strikes = B.ladder(spot, 100.0, L.rungs_each_side(2.5, 100.0, 83_000.0, sd))
        assert strikes[0] <= spot * math.exp(-2.5 * sd) and strikes[-1] >= spot * math.exp(2.5 * sd)


def test_the_spot_band_ends_where_the_step_rounds_differently_or_the_window_fails():
    from opts import stage_binrules as R
    rows = [{"currency": "BTC", "kind": "hourly", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "step_usd": 100.0, "sd_bps": 20.0}]
    lo, hi = R.spot_band("BTC", "hourly", rows, 83_000.0, 5)
    assert lo < 83_000.0 < hi
    assert P.bad_quote_shift_bps(5) <= P.REACH * 100.0 / hi * 1e4 + 1e-9
    assert B.round_step(0.5 * 0.002 * lo * 0.97) != 100.0
    assert B.round_step(0.5 * 0.002 * hi * 1.03) != 100.0 or P.bad_quote_shift_bps(5) > P.REACH * 100.0 / (hi * 1.03) * 1e4


def test_daily_strikes_a_push_can_flip_beside_a_weekly_strike():
    # On the daily grid, the push reaches the strike and the next one, with the push's ends included.
    assert P.daily_strikes_in_reach(500.0, 500.0, offset_share=0.0) == 2
    # Half a rung off the grid, the push reaches one strike on each side of the weekly strike within 500.
    assert P.daily_strikes_in_reach(500.0, 500.0) == 2
    # A push of less than half a rung reaches none.
    assert P.daily_strikes_in_reach(100.0, 500.0) == 0
    assert P.daily_strikes_in_reach(1300.0, 500.0) == 3
    # A quarter of a weekly rung of $500 is $125, over a daily rung of $100. The push straddles the weekly strike.
    assert P.daily_strikes_in_reach(125.0, 100.0) == 2
    # When the grids may coincide, the weekly strike is itself a daily strike.
    assert P.daily_strikes_in_reach(100.0, 500.0, compatible=False) == 1


def test_a_weekly_step_is_compatible_with_a_daily_step_that_divides_it():
    assert P.steps_compatible(2000.0, 500.0) and P.steps_compatible(500.0, 500.0)
    assert not P.steps_compatible(2500.0, 1000.0) and not P.steps_compatible(250.0, 500.0)
    assert L.weekly_step(2500.0, 1000.0) in (2000.0, 3000.0) and P.steps_compatible(L.weekly_step(2500.0, 1000.0), 1000.0)
    # The weekly step is never below the daily step.
    assert L.weekly_step(100.0, 500.0) == 500.0


def test_the_weekly_ceiling_is_net_of_the_daily_strikes_its_push_reaches():
    # The push reaches two daily strikes.
    assert P.weekly_ceiling_net_of_daily(1_000_000.0, 130_000.0, 500.0, 500.0) == 740_000.0
    # The result is never below zero.
    assert P.weekly_ceiling_net_of_daily(100_000.0, 130_000.0, 500.0, 500.0) == 0.0


def test_the_reference_index_is_the_one_given_else_the_last_candle(monkeypatch):
    monkeypatch.setattr(L, "last_price", lambda cur: 83_678.29)
    assert L.reference_spot("BTC") == 83_678.29
    assert L.reference_spot("BTC", L.parse_spots(["BTC=105000", "ETH=3100"])) == 105_000.0
    assert L.reference_spot("ETH", {"BTC": 1.0}) == 83_678.29
    with pytest.raises(ValueError):
        L.parse_spots(["XRP=1"])
    with pytest.raises(ValueError):
        L.reference_spot("BTC", {"BTC": -1.0})


def test_the_ceilings_are_priced_at_the_rung_of_the_bands_top():
    from opts import stage_binrules as R
    # The rung at the band's top is 12 basis points times 83,000 over 99,600, which is 10.
    assert R.ceiling_spacing_bps(12.0, 83_000.0, 99_600.0) == pytest.approx(10.0)
    # A band that ends at the reference price changes nothing.
    assert R.ceiling_spacing_bps(12.0, 83_000.0, 83_000.0) == 12.0


def test_a_weekly_step_follows_the_daily_step_it_is_held_with():
    d = L.ladder_step("daily", 0.5, 0.02, 100_000.0)
    # The round weekly step is not a multiple of the daily step.
    assert d == 1000.0 and B.round_step(0.5 * 0.05 * 100_000.0) == 2500.0
    w = L.ladder_step("weekly", 0.5, 0.05, 100_000.0, d)
    # The nearest whole multiple in log distance is 3,000. The candidates are 2,000 and 3,000, and 3,000 is nearer to
    # 2,500.
    assert w == 3000.0
    assert L.weekly_step(2400.0, 1000.0) == 2000.0 and L.weekly_step(2600.0, 1000.0) == 3000.0 and L.weekly_step(100.0, 500.0) == 500.0


def test_the_weekly_band_uses_the_weekly_step_rule_and_is_one_unbroken_run():
    from opts import stage_binrules as R
    d = L.ladder_step("daily", 0.5, 0.02, 100_000.0)
    step = L.ladder_step("weekly", 0.5, 0.05, 100_000.0, d)
    rows = [{"currency": "BTC", "kind": "daily", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": 200.0, "step_usd": d},
            {"currency": "BTC", "kind": "weekly", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": 500.0, "step_usd": step}]
    lo, hi = R.spot_band("BTC", "weekly", rows, 100_000.0, 30)

    def at(s):
        return L.ladder_step("weekly", 0.5, 0.05, s, L.ladder_step("daily", 0.5, 0.02, s))

    def ok(s):
        return at(s) == step and P.bad_quote_shift_bps(30) <= P.REACH * step / s * 1e4

    assert lo < 100_000.0 < hi and ok(lo) and ok(hi)
    assert not ok(lo / 1.005) and not ok(hi * 1.005)


def test_the_weekly_band_stops_where_its_step_changes_and_does_not_reach_a_later_run():
    from opts import stage_binrules as R
    # BTC's 10th percentile deviations. The weekly step is $5,000 from about $194.3k to $225.1k, and $6,000 up to
    # $356.0k.
    spot, dsd, wsd = 200_000.0, 0.01256, 0.03639
    d = L.ladder_step("daily", 0.5, dsd, spot)
    step = L.ladder_step("weekly", 0.5, wsd, spot, d)
    rows = [{"currency": "BTC", "kind": "daily", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": dsd * 1e4, "step_usd": d},
            {"currency": "BTC", "kind": "weekly", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": wsd * 1e4, "step_usd": step}]

    def at(s):
        return L.ladder_step("weekly", 0.5, wsd, s, L.ladder_step("daily", 0.5, dsd, s))

    # The step leaves 5,000 and returns to it past a gap.
    assert step == 5000.0 and at(240_000.0) == 6000.0 and at(360_000.0) == 5000.0
    lo, hi = R.spot_band("BTC", "weekly", rows, spot, 30)
    assert lo < spot < hi < 226_000.0


def test_a_weekly_step_can_fall_as_the_daily_step_grows_and_the_protections_are_set_on_the_smallest():
    from opts import stage_binrules as R
    # BTC's 10th percentile deviations, derived again at $35,000.
    spot, dsd, wsd = 35_000.0, 0.01256, 0.03639
    at = lambda f: (L.ladder_step("daily", 0.5, dsd * f, spot), L.ladder_step("weekly", 0.5, wsd * f, spot, L.ladder_step("daily", 0.5, dsd * f, spot)))
    # The daily step grows from 200 to 250, and the weekly step falls from 600 to 500.
    assert at(1.0) == (200.0, 600.0) and at(1.03) == (250.0, 500.0)
    rows = [{"currency": "BTC", "kind": "daily", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": dsd * 1e4, "step_usd": 200.0},
            {"currency": "BTC", "kind": "weekly", "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "sd_bps": wsd * 1e4, "step_usd": 600.0}]
    # This is at the 10th percentile level alone.
    assert R.rung_spacing_bps("BTC", "weekly", rows, spot) == pytest.approx(600.0 / spot * 1e4)
    # These are the levels from the 10th percentile up.
    sds = {k: [x * f for f in (1.0, 1.03, 1.2, 1.5)] for k, x in (("daily", dsd), ("weekly", wsd))}
    smallest = min(at(f)[1] for f in (1.0, 1.03, 1.2, 1.5))
    assert smallest == 500.0
    assert R.rung_spacing_bps("BTC", "weekly", rows, spot, sds) == pytest.approx(smallest / spot * 1e4)
    lo, hi = R.spot_band("BTC", "weekly", rows, spot, 30, sds)
    # The reference price is inside the band of the smaller step.
    assert lo < spot < hi
    step_at = lambda s: min(L.ladder_step("weekly", 0.5, wsd * f, s, L.ladder_step("daily", 0.5, dsd * f, s)) for f in (1.0, 1.03, 1.2, 1.5))
    assert step_at(lo) == step_at(hi) == smallest and step_at(hi * 1.005) != smallest

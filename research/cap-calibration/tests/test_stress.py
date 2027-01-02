"""Tests the stress-trigger calibration.

The tests cover the replication of the engine's move measure, the hysteresis level series, the choice rules and the
utilisation statistics.
"""

import numpy as np
import pytest

from model import simulate, stress


def test_a_constant_mid_reads_zero_move():
    mids = np.full((2, 600), 100.0)
    assert stress.engine_move_measures(mids, window_s=60).max() == 0.0


def test_the_move_measure_tracks_the_window_extremes():
    # The window is 10 seconds, and the buckets are 1 second. A rise of 1% from the window low, followed by a flat
    # mid, reads the distance to the low.
    mids = np.ones((1, 30))
    mids[0, 10] = 1.01  # This is a new high. The reading at t=10 against the window low of 1.0 is 100 bps.
    mids[0, 11:] = 1.01
    measure = stress.engine_move_measures(mids, window_s=10)
    assert measure[0, 10] == pytest.approx(100.0, rel=1e-9)  # (1.01 - 1.0) / 1.0
    # From t=11 to t=19, the mid sits at the window's high, which is 1% above the window's low.
    assert measure[0, 15] == pytest.approx((1.01 - 1.0) / 1.0 * 1e4, rel=1e-9)
    # From t=20, the last mid of 1.0, at t=9, is more than 10 seconds old and has left the window. Only mids of 1.01
    # remain.
    assert measure[0, 25] == 0.0


def test_the_move_measure_uses_the_larger_side():
    # The mid is 1% above the window low and 0.98% below the window high, so the reading is the larger, low side.
    mids = np.ones((1, 20))
    mids[0, 5:] = 1.02  # The high is 1.02. The mid then drops to 1.01 at t=10.
    mids[0, 10:] = 1.01
    measure = stress.engine_move_measures(mids, window_s=10)
    assert measure[0, 12] == pytest.approx((1.01 - 1.0) / 1.0 * 1e4, rel=1e-9)


def test_a_bucket_holds_its_lowest_and_highest_mid():
    # The window is 20 seconds, and the buckets are 2 seconds. The dip at t=0 is the oldest sample of its bucket, and
    # the recovery at t=1 is the newest. At t=21, the dip alone is expired, because 21 > 20. The bucket outlives the
    # dip, because its newest mid is 20 seconds old. The engine therefore still reads the dip. A per-second
    # compaction would evict the dip and read zero. One second later, the bucket itself has left the window.
    mids = np.ones((1, 30))
    mids[0, 0] = 0.99
    measure = stress.engine_move_measures(mids, window_s=20)
    reading = (1.0 - 0.99) / 0.99 * 1e4
    assert measure[0, 2] == pytest.approx(reading, rel=1e-9)
    assert measure[0, 21] == pytest.approx(reading, rel=1e-9)
    assert measure[0, 22] == 0.0


def test_a_bucket_holds_a_high_past_its_oldest_sample():
    # This is the high side. A spike at the start of its bucket survives its own expiry, because of the bucket's
    # newest sample. The reading is (high - mid)/high.
    mids = np.ones((1, 30))
    mids[0, 0] = 1.01
    measure = stress.engine_move_measures(mids, window_s=20)
    reading = (1.01 - 1.0) / 1.01 * 1e4
    assert measure[0, 21] == pytest.approx(reading, rel=1e-9)
    assert measure[0, 22] == 0.0


def test_the_level_rises_at_once_and_steps_down_only_after_the_cooldown():
    measure = np.zeros(1000)
    measure[100:103] = 200  # The reading crosses both thresholds for 3 seconds.
    measure[500:502] = 60  # The reading crosses t1 only.
    levels = stress.stress_levels(measure, t1=50, t2=150, cooldown_s=300)
    assert levels[99] == 0
    assert levels[100] == 2  # The level rises at once.
    assert levels[103] == 2  # The level holds past the crossing.
    assert levels[399] == 2  # The cooldown runs for 300 seconds after the rise, so the level cannot yet step down.
    assert levels[400] == 0  # The step down goes to the current target, skipping level 1.
    assert levels[499] == 0
    assert levels[500] == 1  # A crossing of t1 after the cooldown raises the level to 1 at once.
    assert levels[799] == 1
    assert levels[800] == 0  # The level steps back down 300 seconds later.


def test_the_fast_level_algorithm_matches_the_second_by_second_loop():
    rng = np.random.default_rng(3)
    for _ in range(20):
        measure = rng.choice([0.0, 40.0, 160.0, 300.0], size=5000, p=[0.9, 0.06, 0.03, 0.01])
        slow = stress.stress_levels(measure, t1=50, t2=150, cooldown_s=300)
        fast = stress._crossing_events(measure, t1=50, t2=150, cooldown_s=300)
        assert np.array_equal(slow, fast)


def move_row(symbol, mix, t1, t2, time_l1, time_l2, vol_pct):
    return {
        "symbol": symbol,
        "window_s": 60,
        "mix": mix,
        "sigma_min_bps": 0,
        "q50": 0,
        "q90": 0,
        "q99": 0,
        "q999": 0,
        "t1": t1,
        "t2": t2,
        "time_l1": time_l1,
        "time_l2": time_l2,
        "vol_pct_l1": vol_pct,
    }


def test_choose_move_takes_the_most_protective_candidate_passing_every_bound():
    rows = []
    # The loosest candidate reports the best volatility percentile, a metric that rises with the threshold. The
    # choice still falls on the most protective candidate that is within the time limits.
    for t1, t2, l1, l2, pct in ((50, 150, 0.002, 0.0002, 0.8), (60, 150, 0.001, 0.0001, 0.9), (150, 300, 0.0001, 0.0, 0.99)):
        rows.append(move_row("BTC-USD", 1.0, t1, t2, l1, l2, pct))
        rows.append(move_row("EUR-USD", 0.0, t1, t2, 0.0, 0.0, None))
    choice = stress.choose_move(rows, window_s=60)
    assert (choice["move_bps_l1"], choice["move_bps_l2"]) == (50, 150)
    assert choice["mean_vol_pct_l1"] == 0.8


def test_choose_move_rejects_a_candidate_over_the_time_bounds():
    rows = [move_row("BTC-USD", 1.0, 50, 150, 0.05, 0.0, 0.95)]
    with pytest.raises(ValueError):
        stress.choose_move(rows, window_s=60)


def genesis_with_bounds(bounds):
    return {"markets": [{"symbol": s, "price_rules": {"max_divergence_bps": b}} for s, b in bounds.items()]}


def test_choose_divergence_covers_the_spread_on_the_tightest_market():
    genesis = genesis_with_bounds({"EUR-USD": 5, "BTC-USD": 25})
    choice = stress.choose_divergence(genesis)
    # For level 1, d/2 >= 2 bps needs a reading of 4 bps. With the engine's truncated share, a share of 6000 fires at
    # 3 bps, and 6001 is the lowest share that fires at 4 bps. For level 2, d/2 >= 10 bps needs a reading of 20 bps.
    # A bound of 5 cannot reach that, so the fallback share of 9500 applies.
    assert choice == {
        "divergence_share_l1": 6001,
        "divergence_share_l2": 9500,
        "tightest_bound_bps": 5,
        "level1": "share",
        "level2": "fallback",
    }


def test_divergence_tables_report_bps_costs_at_fire():
    rows = stress.divergence_tables(genesis_with_bounds({"EUR-USD": 5, "BTC-USD": 25}))
    by = {(r["symbol"], r["share"]): r for r in rows}
    eur = by[("EUR-USD", "calibrated")]
    assert eur["divergence_bps_l1"] == 4.0
    assert eur["worst_cost_l1"] == 2.0  # The cost equals the level-1 spread, so the protection rule binds.
    btc = by[("BTC-USD", "launch")]
    assert btc["divergence_bps_l1"] == 15.0
    assert btc["expected_cost_l1"] == pytest.approx(3.75)


def test_utilisation_rows_aggregate_histograms_and_keep_levels_ordered():
    from run import inputs

    _, sim, bars, flow, markets = inputs()
    scenario = sim.Scenario(name="util-test", paths=4, batch_paths=4, days=6, utilisation_stats=True)
    floors = np.full((1, len(markets.symbols)), 1e7)
    out = sim.run_batch(scenario, markets, bars, flow, floors, np.array([1e15]), 99, 4)
    gaps = stress.gap_tables(bars, markets.symbols)
    rows = stress.utilisation_rows(out, markets.symbols, ["uniform_10M"], gaps)
    by_market = {}
    for row in rows:
        by_market.setdefault(row["symbol"], []).append(row)
    assert by_market, "expected utilisation rows"
    hist = out["util_hist"].sum(axis=0)
    expo = out["util_expo"].sum(axis=0)
    for symbol, market_rows in by_market.items():
        m = markets.symbols.index(symbol)
        levels = [r["level_bps"] for r in market_rows]
        fires = [r["fire_rate"] for r in market_rows]
        assert levels == sorted(levels)
        assert fires == sorted(fires, reverse=True)  # Higher levels fire no more often.
        assert all(0.0 <= f <= 1.0 for f in fires)
        # Open hours fill the histogram; exposure is recorded on open hours only.
        assert hist[:, m, 0].sum() == pytest.approx(market_rows[0]["open_hours"])
        assert expo[:, m, 0].sum() <= 1e7 * hist[:, m, 0].sum()
        assert market_rows[0]["gap_p99_bps"] == gaps[symbol]["gap_p99_bps"]


def test_utilisation_records_exact_buckets_exposure_and_batches():
    """Tests the utilisation statistics on a deterministic week, merged across two batches.

    Each hour, 1 USD of margin opens a 200:1 long that closes two hours later. The price is flat, and the floors are
    $1,000 and $2,000. The book after the first hour's opens is $200. From hour 1 on, the book is $400. The test
    checks the exact buckets and the exact sums of exposure.
    """
    from model import prices
    from model.flow import Flow, FlowClass

    week = np.zeros((prices.WEEK, 1, 4), dtype=np.int32)
    markets = simulate.Markets(
        symbols=["TEST"],
        margin_rate=np.array([0.005]),
        schedule=["S"],
        cap_bps=np.array([5000]),
        total_cap_bps=20000,
        fin_long=np.array([0.0]),
        fin_short=np.array([0.0]),
        mix=np.array([1.0]),
        open_hours_per_week=np.array([168.0]),
        columns=np.array([0]),
        fx_columns=np.array([-1]),
        fx_invert=np.array([False]),
    )
    tiny = (np.array([1e-6, 1e9]), np.array([1.0, 1.0]))  # Every order fits any positive room.
    flow = Flow(
        classes=[FlowClass(kind="directional", hold_h=2, bucket=0, margin_share=1.0, mean_hold_h=2.0, mean_sqrt_hold_h=np.sqrt(2.0), long_share=1.0)],
        leverage={(kind, mapping, "S"): np.array([200.0]) for kind in simulate.KINDS for mapping in ("capped", "relative")},
        daily_margin=np.array([24.0]),
        sizes={(kind, mapping, "S"): tiny for kind in simulate.KINDS for mapping in ("capped", "relative")},
        long_share_ar1=0.0,
        long_share_resid_sd=0.0,
        long_share_slope=0.0,
    )
    scenario = simulate.Scenario(name="det", paths=2, batch_paths=1, days=7, utilisation_stats=True)
    floors = np.array([[1000.0], [2000.0]])
    (out,) = simulate.run_many([(scenario, markets, week, flow, floors, np.array([1e15, 1e15]))], 2)
    hist = out["util_hist"].sum(axis=0)[:, 0, :]
    expo = out["util_expo"].sum(axis=0)[:, 0, :]
    # The recording catches the book after the hour's opens. At hour 0, it holds the just-opened $200 long, which is
    # 20% of $1,000 and 10% of $2,000. From hour 1 through the last hour, this hour's long and the previous hour's
    # long are both open. That is $400, which is 40% on the first lane and 20% on the second.
    assert hist[20, 0] == 2 and hist[40, 0] == 2 * 167
    assert hist[10, 1] == 2 and hist[20, 1] == 2 * 167
    assert expo[40, 0] == pytest.approx(400.0 * 2 * 167)
    assert expo[20, 1] == pytest.approx(400.0 * 2 * 167)
    assert hist.sum() == 2 * 2 * 168  # The test has two lanes and records every hour of the week.
    assert hist[41:, 0].sum() == 0 and expo[:10, 1].sum() == 0


def utilisation_row(family, symbol, level, fire, expo=0.0, gap=100.0):
    return {
        "family": family,
        "symbol": symbol,
        "level_bps": level,
        "open_hours": 1000,
        "fire_rate": fire,
        "mean_exposure_usd": float(expo),
        "gap_p99_bps": gap,
        "p99_hole_usd": 0.0,
    }


def test_choose_utilisation_takes_the_lowest_level_within_the_bounds():
    # BTC-USD carries the flow. EUR-USD is the small market that `UTIL_L1_MAX_TIME` limits. The family `uniform_1M`
    # is reported and does not calibrate the choice.
    rows = []
    for family in ("house_cash_1pct", "uniform_10M", "uniform_1M"):
        for level, fire_btc, fire_eur in ((5000, 0.05, 0.01), (6000, 0.015, 0.03), (7000, 0.01, 0.06)):
            rows.append(utilisation_row(family, "BTC-USD", level, fire_btc))
            rows.append(utilisation_row(family, "EUR-USD", level, fire_eur))
    choice = stress.choose_utilisation(rows, {"BTC-USD": 0.9, "EUR-USD": 0.1})
    # Level 5000 fails the flow-weighted limit, because 0.05 * 0.9 + 0.01 * 0.1 = 0.046 is above 0.02. Level 6000
    # passes that limit, at 0.015 * 0.9 + 0.03 * 0.1 = 0.0165, and it passes the per-market limit, because 0.03 is
    # below 0.05. The limits exclude the `uniform_1M` family.
    assert choice["utilisation_bps_l1"] == 6000
    assert choice["utilisation_bps_l2"] == 9500
    assert choice["fire_rate_by_family"]["uniform_1M" if "uniform_1M" in choice["fire_rate_by_family"] else "house_cash_1pct"] <= 0.02


def test_choose_utilisation_names_no_level_when_every_candidate_is_over_the_bounds():
    rows = [utilisation_row("house_cash_1pct", "BTC-USD", level, 0.05 - level / 1e6) for level in (5000, 6000, 7000)]
    choice = stress.choose_utilisation(rows, {"BTC-USD": 1.0})
    assert choice["utilisation_bps_l1"] is None
    assert choice["utilisation_bps_l2"] == 9500
    assert choice["highest_level_checked_bps"] == 7000
    assert choice["fire_rate_by_family"] == {"house_cash_1pct": 0.043}
    assert choice["worst_market_fire_rate"] == 0.043


def test_choose_move_flow_weighted_bound_decides_across_markets():
    # Every market spends 3% of the time at level 1. That passes the per-market limit of 5%, but it fails the
    # flow-weighted limit of 1%. A denominator that was five times too large would deflate the weighted time to 0.6%
    # and pass it. The choice must fall through to the candidate that is within the limits.
    rows = []
    for t1, t2, per_market in ((75, 200, 0.03), (150, 300, 0.0002)):
        for i in range(20):
            rows.append(move_row(f"M{i:02d}", 0.05, t1, t2, per_market, 0.0, 0.9))
    choice = stress.choose_move(rows, window_s=60)
    assert (choice["move_bps_l1"], choice["move_bps_l2"]) == (150, 300)


def test_utilisation_records_one_hour_positions():
    """Tests that the utilisation statistics record a position that is held for one hour.

    A one-hour position settles at the top of the next hour, but it is outstanding for the hour in between. The
    book after the hour's opens carries it, so the histogram must see it.
    """
    from model import prices
    from model.flow import Flow, FlowClass

    week = np.zeros((prices.WEEK, 1, 4), dtype=np.int32)
    markets = simulate.Markets(
        symbols=["TEST"],
        margin_rate=np.array([0.005]),
        schedule=["S"],
        cap_bps=np.array([5000]),
        total_cap_bps=20000,
        fin_long=np.array([0.0]),
        fin_short=np.array([0.0]),
        mix=np.array([1.0]),
        open_hours_per_week=np.array([168.0]),
        columns=np.array([0]),
        fx_columns=np.array([-1]),
        fx_invert=np.array([False]),
    )
    tiny = (np.array([1e-6, 1e9]), np.array([1.0, 1.0]))
    flow = Flow(
        classes=[FlowClass(kind="directional", hold_h=1, bucket=0, margin_share=1.0, mean_hold_h=1.0, mean_sqrt_hold_h=1.0, long_share=1.0)],
        leverage={(kind, mapping, "S"): np.array([200.0]) for kind in simulate.KINDS for mapping in ("capped", "relative")},
        daily_margin=np.array([24.0]),
        sizes={(kind, mapping, "S"): tiny for kind in simulate.KINDS for mapping in ("capped", "relative")},
        long_share_ar1=0.0,
        long_share_resid_sd=0.0,
        long_share_slope=0.0,
    )
    scenario = simulate.Scenario(name="one-hour", paths=2, batch_paths=2, days=7, utilisation_stats=True)
    floors = np.array([[1000.0]])
    out = simulate.run_batch(scenario, markets, week, flow, floors, np.array([1e15]), 5, 2)
    hist = out["util_hist"].sum(axis=0)[:, 0, 0]
    # The book holds $200 after every hour's opens, which is 20% of the floor of $1,000, in every recorded hour.
    assert hist[20] == 2 * 168
    assert hist.sum() == 2 * 168


def test_the_hysteresis_level_does_not_leak_between_simulated_hours():
    measure = np.zeros((2, 4000))
    measure[0, 100:103] = 200  # Hour 0 crosses both thresholds for 3 seconds.
    measure[0, 3900:3903] = 200  # It crosses again about 100 seconds before its end, and the level still holds at 4000.
    measure[1, :] = 0  # Hour 1 is quiet.
    levels = stress._crossing_events(measure, t1=50, t2=150, cooldown_s=300)
    assert levels[0, 100] == 2
    assert levels[0, 3999] == 2  # An active cooldown reaches the end of the row.
    assert levels[1].max() == 0  # None of the level carries into the independent hour.


def test_choose_move_rejects_on_the_level2_and_worst_market_bounds():
    rows = []
    # Candidate A passes every aggregate limit except the one for level 2.
    rows.append(move_row("BTC-USD", 1.0, 75, 200, 0.001, 0.005, 0.9))
    # Candidate B passes the flow-weighted limits. One market is over the per-market limit, and that is the only limit
    # that it fails.
    rows.append(move_row("BTC-USD", 0.99, 150, 300, 0.001, 0.0, 0.9))
    rows.append(move_row("TSLA", 0.01, 150, 300, 0.06, 0.0, 0.9))
    # Candidate C is within every limit.
    rows.append(move_row("BTC-USD", 1.0, 200, 400, 0.0005, 0.0, 0.9))
    choice = stress.choose_move(rows, window_s=60)
    assert (choice["move_bps_l1"], choice["move_bps_l2"]) == (200, 400)


def test_choose_utilisation_excludes_the_uniform_1m_family_from_the_bounds():
    rows = []
    for family in ("house_cash_1pct", "uniform_10M"):
        # Candidate 6000 passes the flow-weighted limit and fails only the per-market limit, on TSLA. Candidate 7000
        # passes every limit, so the per-market limit alone decides between them.
        rows += [
            utilisation_row(family, "BTC-USD", 6000, 0.01),
            utilisation_row(family, "TSLA", 6000, 0.09),
            utilisation_row(family, "BTC-USD", 7000, 0.01),
            utilisation_row(family, "TSLA", 7000, 0.01),
        ]
    # The rates of `uniform_1M` would fail the limit if they were counted. The choice ignores that family.
    rows += [
        utilisation_row("uniform_1M", "BTC-USD", 6000, 0.5),
        utilisation_row("uniform_1M", "BTC-USD", 7000, 0.4),
    ]
    choice = stress.choose_utilisation(rows, {"BTC-USD": 0.99, "TSLA": 0.01})
    assert choice["utilisation_bps_l1"] == 7000
    assert set(choice["fire_rate_by_family"]) == {"house_cash_1pct", "uniform_10M"}


def test_choose_divergence_handles_a_zero_minimum_spread():
    genesis = genesis_with_bounds({"EUR-USD": 5})
    genesis["params"] = {"stress_levels": [{}, {"min_spread_bps": 0}, {"min_spread_bps": 10}]}
    choice = stress.choose_divergence(genesis)
    # Level 1's zero spread makes the cost criterion vacuous, because widening is free. The level therefore has no
    # divergence trigger. A share of 0 would fire on every reading and not on none. Level 2's criterion of 10 bps
    # still needs a reading of 20 bps. That is infeasible on a bound of 5 bps, so the fallback applies.
    assert choice["divergence_share_l1"] is None
    assert choice["level1"] == "omit"
    assert choice["divergence_share_l2"] == 9500
    assert choice["level2"] == "fallback"


def test_choose_divergence_keeps_a_zero_level2_share():
    # A zero level-2 spread is a valid vacuous choice and is not the infeasible criterion. The explicit check for
    # None must not turn it into the fallback.
    genesis = genesis_with_bounds({"EUR-USD": 5})
    genesis["params"] = {"stress_levels": [{}, {"min_spread_bps": 2}, {"min_spread_bps": 0}]}
    choice = stress.choose_divergence(genesis)
    assert choice["divergence_share_l2"] is None
    assert choice["level2"] == "omit"


def test_the_move_measure_reads_the_high_side_of_a_fall():
    # A mid that falls about 2% below the window's high reads the high side, in basis points of the high.
    mids = np.full((1, 20), 1.02)  # The window is 10 seconds, and the high is 1.02 from t=5 on.
    mids[0, :5] = 1.0
    mids[0, 10:] = 1.0  # The mid is back at 1.0, so (high - mid)/high dominates, and the low side is 0.
    measure = stress.engine_move_measures(mids, window_s=10)
    assert measure[0, 15] == pytest.approx((1.02 - 1.0) / 1.02 * 1e4, rel=1e-9)


def test_utilisation_rows_cover_cap_not_positive_and_empty_markets():
    """Tests the rows for hours whose cap is not positive and for a market with no recorded hours.

    Bucket 101 holds the hours whose cap is not positive, which the engine reads as full utilisation. It counts
    toward every level's fire rate. A market with no recorded hours gets no rows.
    """
    out = {
        "util_hist": np.zeros((1, 102, 2, 1)),
        "util_expo": np.zeros((1, 102, 2, 1)),
    }
    out["util_hist"][0, 101, 0, 0] = 4  # Four hours have a cap that is not positive.
    out["util_hist"][0, 50, 0, 0] = 96  # 96 hours have a utilisation of 50% to 51%.
    out["util_expo"][0, 101, 0, 0] = 4e6
    out["util_expo"][0, 50, 0, 0] = 96 * 1000.0
    gaps = {"MKT": {"gap_p99_bps": 100.0}, "EMPTY": {"gap_p99_bps": 0.0}}
    rows = stress.utilisation_rows(out, ["MKT", "EMPTY"], ["f"], gaps)
    assert {r["symbol"] for r in rows} == {"MKT"}  # The empty market is skipped.
    by_level = {r["level_bps"]: r for r in rows}
    assert by_level[9500]["fire_rate"] == pytest.approx(0.04)  # These are the four hours whose cap is not positive.
    assert by_level[9500]["mean_exposure_usd"] == pytest.approx(1e6)
    assert by_level[5000]["fire_rate"] == pytest.approx(1.0)  # Every recorded hour reaches 50%.


def test_gap_tables_measure_the_next_open_hours_close():
    """Tests the gaps between the closes of consecutive open hours.

    The market has three open hours, with moves of +1%, -2% and +4%. The gaps between their closes are 2% and 4%. The
    first hour's move is not a gap, because no earlier open hour precedes it.
    """
    from model import prices

    bars = np.zeros((prices.WEEK, 1, 4), dtype=np.int32)
    bars[0, 0] = [0, 0, 0, round(np.log1p(0.01) * 1e6)]
    bars[1, 0] = [0, 0, 0, round(np.log1p(-0.02) * 1e6)]
    bars[2, 0] = [0, 0, 0, round(np.log1p(0.04) * 1e6)]
    bars[3:, 0, 0] = prices.CLOSED  # Only the first three hours trade.
    gaps = stress.gap_tables(bars, ["MKT"])
    got = gaps["MKT"]
    assert got["gap_p99_bps"] == pytest.approx(390.0, abs=2.0)
    assert got["gap_p99_bps"] > 300.0  # The 2% move is the smaller of the two gaps, so the p99 is near the 4% move.


def test_a_bucket_updates_its_low_when_a_dip_arrives():
    # A dip inside an existing bucket lowers the bucket's low. The first bucket holds the mids at t=0 and t=1, which
    # are 1.0 and 0.99. The recovery at t=2 opens the next bucket, so the dip stays the window's low.
    mids = np.ones((1, 30))
    mids[0, 1] = 0.99
    measure = stress.engine_move_measures(mids, window_s=20)
    assert measure[0, 2] == pytest.approx((1.0 - 0.99) / 0.99 * 1e4, rel=1e-9)
    assert measure[0, 12] == pytest.approx((1.0 - 0.99) / 0.99 * 1e4, rel=1e-9)

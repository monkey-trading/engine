"""Tests the helpers of `gstops.stages`. The tests cover pooled curves, loading, the premium row of a market, the stress mask and the removal of a gap."""

import numpy as np

from gstops import premium, sim, stages
from gstops.tracks import CLOSED, build


def fake_index(scale: float):
    """Returns a pooled gap curve whose cost grows with the distance, in the group's own units."""
    side = {z: {"boot90_bps": 10.0 * z, "trigger_share": min(1.0, 0.5 / z), "estimable": True} for z in stages.Z}
    return {("G", "pooled", "gap"): {"long": side, "short": side}}


def test_a_pooled_curve_scales_the_distance_and_the_cost_by_the_markets_own_sigma():
    sigma = 0.005
    out, p = stages.pooled_curve(fake_index(1.0), "gap", "G", sigma, 0.0)
    i = int(np.flatnonzero(np.isclose(sim.DISTANCES, 0.01))[0])  # The distance 0.01 is 2 sigma, because 0.01 / 0.005 = 2.
    assert np.isclose(out[i], 10.0 * 2.0 * sigma)
    assert np.isclose(p[i], 0.25)


def test_a_pooled_curve_is_unpriced_outside_the_pooled_grid_and_adds_the_spread():
    out, _ = stages.pooled_curve(fake_index(1.0), "gap", "G", 0.001, 1.5)  # The distance 0.002 is 2 sigma, which is inside the pooled grid. The distance 0.1 is 100 sigma, which is outside it.
    assert np.isnan(out[-1]) and np.isclose(out[2], 10.0 * 2.0 * 0.001 + 1.5)


def test_load_puts_the_tail_ratio_on_the_shortfall_and_not_on_the_spread():
    assert np.isclose(stages.load(5.0, 2.0, 1.0), 9.0)


def test_market_premium_returns_nothing_when_no_distance_holds_to_the_share():
    curve = np.full(len(sim.DISTANCES), 1000.0)
    assert stages.market_premium({"min_level_distance_bps": 0}, curve, 1 / 3, {"average": curve}) == {}


def test_market_premium_reports_what_a_fixed_premium_does_at_wider_distances():
    curve = np.full(len(sim.DISTANCES), np.nan)
    curve[:6] = [20.0, 20.0, 20.0, 20.0, 22.0, 30.0]  # The premiums, in bps, at the distances 5, 10, 20, 30, 50 and 75 bps.
    row = stages.market_premium({"min_level_distance_bps": 0}, curve, 0.5, {"average": curve})
    assert row["min_distance_bps"] == 50.0 and row["premium_bps"] == 22.0     # 22 bps is 44% of 50 bps, and 20 bps is 67% of 30 bps.
    assert np.isclose(row["worst_undercharge"], 22.0 / 30.0 - 1) and np.isclose(row["overcharge_at_next"], 22.0 / 30.0 - 1)


def test_stress_mask_picks_the_hours_after_a_fast_move():
    from datetime import datetime

    rows = np.tile(np.array([0, 1000, -1000, 0], dtype=np.int32), (1000, 1))
    for k in (100, 400, 700):
        rows[k] = [0, 30000, -30000, 0]
    t = build("T", "fx", rows, 1 / 24, 1.0, datetime(2025, 1, 6))
    picked = np.flatnonzero(stages.stress_mask(0.998)(t, np.arange(len(rows))))
    assert list(picked) == [k + i for k in (100, 400, 700) for i in range(4)]


def test_a_market_with_no_distance_at_a_third_takes_the_first_wider_share_that_has_one():
    n = len(sim.DISTANCES)
    loaded = np.full(n, np.nan)
    loaded[:6] = [60.0, 60.0, 60.0, 60.0, 60.0, 60.0]   # The premium is 60 bps at 5 to 75 bps, which is 80% of 75 bps and never a third.
    loaded[6] = 60.0                                     # At 100 bps, the premium is 60% of the distance.
    loaded[7:9] = [60.0, 60.0]                           # At 125 and 150 bps, the premium is 48% and 40% of the distance.
    row = stages.proposed_row({"min_level_distance_bps": 0}, loaded, {"average": loaded})
    assert row["share_used"] == 0.5 and row["min_distance_bps"] == 125.0     # The premium is 48% of 125 bps. No distance meets a third.


def test_loaded_curves_leave_the_shares_gap_curves_unloaded_and_load_the_rest():
    n = len(sim.DISTANCES)
    c = {"average": np.full(n, 10.0), "average_p": np.ones(n), "gap": np.full(n, 20.0), "gap_p": np.ones(n)}
    share = stages.loaded_curves(c, 2.0, 1.0, "SHARES")
    other = stages.loaded_curves(c, 2.0, 1.0, "fx")
    assert np.allclose(share["average"], 19.0) and np.allclose(share["gap"], 20.0)
    assert np.allclose(other["average"], 19.0) and np.allclose(other["gap"], 39.0)


def test_a_removed_gap_leaves_the_path_after_it_where_it_would_have_been():
    from datetime import datetime

    from gstops import events
    from gstops.tracks import shift_gaps

    grid = np.array([[0, 1000, -1000, 0]] * 3 + [[CLOSED] * 4] * 20 + [[-50000, 1000, -1000, 0]] + [[0, 1000, -1000, 0]] * 3, dtype=np.int32)
    t = build("T", "equity", grid, 1 / 24, 1.0, datetime(2025, 1, 6))
    ((k, gap),) = events.closure_gaps(t).items()
    assert np.isclose(gap, -0.05)
    before = t.close[-1]
    shift_gaps(t, {k: -gap})
    assert np.isclose(events.closure_gaps(t)[k], 0.0) and np.isclose(t.close[-1], before + 0.05)

"""Tests the weekly aggregation of stops, the premium curve, the minimum and maximum distances, and the mixture of entry modes."""

import numpy as np

from gstops import premium, sim


def test_aggregate_reads_the_shortfall_and_the_trigger_rate_the_gaps_imply():
    """On a path of known overnight gaps, the mean shortfall given a trigger equals the mean cost of each gap that passes the level."""
    from datetime import datetime

    from gstops import stops
    from gstops.tracks import build

    gaps = np.array([-0.02, 0.01, -0.004, -0.05, 0.03, -0.012, 0.0, -0.03] * 40)
    rows = [(0.0, 0.0, 0.0, 0.0)] + [(g, 0.0, 0.0, 0.0) for g in gaps]
    bars = np.array([[round(v * 1e6) for v in r] for r in rows], dtype=np.int32)
    track = build("T", "equity", bars, 1.0, 6.5, datetime(2025, 1, 6))
    d = 0.01
    agg = stops.aggregate(track, "gap", "long", distances=np.array([d]))
    seen = gaps[: len(gaps) - 4]  # The last entries have no room to run, because `entries_for` drops an entry that is too close to the end of the track.
    hit = (1 - d) - np.exp(seen)
    trig = hit > 0
    est = stops.es_given_trig(agg.shortfall.sum(0), agg.triggers.sum(0))
    assert agg.triggers.sum() == trig.sum()
    assert np.isclose(est[0], hit[trig].mean(), rtol=1e-4)
    # Entries that never trigger do not change the result.
    longer = np.concatenate([np.full(100, 0.001), gaps])
    rows2 = [(0.0, 0.0, 0.0, 0.0)] + [(g, 0.0, 0.0, 0.0) for g in longer]
    track2 = build("T", "equity", np.array([[round(v * 1e6) for v in r] for r in rows2], dtype=np.int32), 1.0, 6.5, datetime(2025, 1, 6))
    agg2 = stops.aggregate(track2, "gap", "long", distances=np.array([d]))
    assert np.isclose(stops.es_given_trig(agg2.shortfall.sum(0), agg2.triggers.sum(0))[0], est[0], rtol=1e-4)


def test_a_week_id_is_a_calendar_week_even_when_the_track_starts_on_a_friday():
    from datetime import datetime

    from gstops.tracks import build

    friday = datetime(2016, 1, 1)
    bars = np.zeros((20, 4), dtype=np.int32)
    t = build("T", "equity", bars, 1.0, 6.5, friday)
    ids = np.floor((t.t + t.week_offset) / 7).astype(int)
    assert ids[0] == ids[2] and ids[3] == ids[9] and ids[2] != ids[3]  # The first week runs from Friday to Sunday, and each later week from Monday to Sunday.


def test_premium_curve_takes_the_dearer_side_and_adds_the_spread():
    by_side = {"long": {d: {"boot90_bps": 5.0} for d in sim.DISTANCES}, "short": {d: {"boot90_bps": 8.0} for d in sim.DISTANCES}}
    assert np.allclose(premium.premium_curve(by_side, 0.5), 8.5)


def test_an_unpriced_distance_stays_unpriced():
    side = {d: {"boot90_bps": np.nan} for d in sim.DISTANCES}
    assert np.isnan(premium.premium_curve({"long": side}, 1.0)).all()


def test_minimum_distance_is_the_first_priced_distance_within_the_share():
    curve = np.full(len(sim.DISTANCES), np.nan)
    curve[:6] = [40.0, 30.0, 20.0, 15.0, 12.0, 11.0]  # The premiums, in bps, at the distances 5, 10, 20, 30, 50 and 75 bps.
    at = premium.minimum_distance(curve, share=0.25)
    assert sim.DISTANCES[at] == 0.005          # 12 bps is at most 25% of 50 bps, and 15 bps is more than 25% of 30 bps.
    assert sim.DISTANCES[premium.minimum_distance(curve, 0.25, floor=0.0075)] == 0.0075
    assert premium.minimum_distance(curve, share=0.01) is None


def test_maximum_distance_stops_at_the_first_dearer_distance_or_gap_in_the_data():
    curve = np.full(len(sim.DISTANCES), np.nan)
    curve[:5] = [10.0, 10.0, 11.0, 13.0, 20.0]
    assert premium.maximum_distance(curve, 1, tolerance=0.25) == 2   # 11 is at most 12.5, and 13 is more than 12.5.
    curve[5] = 10.0
    assert premium.maximum_distance(curve, 0, tolerance=0.25) == 2


def test_over_charge_is_positive_where_the_fixed_premium_exceeds_the_cost():
    curve = np.array([10.0, 20.0, 5.0])
    assert np.allclose(premium.over_charge(curve, 1), [1.0, 0.0, 3.0])


def test_a_book_with_no_gap_timed_stops_pays_the_random_entry_cost_and_one_with_all_pays_the_gap_cost():
    n = len(sim.DISTANCES)
    a, pa = np.full(n, 4.0), np.full(n, 0.5)
    g, pg = np.full(n, 40.0), np.full(n, 0.1)
    assert np.allclose(premium.mixture(a, pa, g, pg, 0.0), 4.0)
    assert np.allclose(premium.mixture(a, pa, g, pg, 1.0), 40.0)
    half = premium.mixture(a, pa, g, pg, 0.5)  # The mixture is (0.5 x 0.1 x 40 + 0.5 x 0.5 x 4) / (0.5 x 0.1 + 0.5 x 0.5).
    assert np.allclose(half, (0.05 * 40 + 0.25 * 4) / 0.3)


def test_where_the_gap_cost_is_unpriced_it_keeps_the_last_priced_cost_and_chance():
    n = len(sim.DISTANCES)
    a, pa = np.full(n, 4.0), np.full(n, 0.5)
    g, pg = np.full(n, np.nan), np.zeros(n)
    g[:3], pg[:3] = [30.0, 40.0, 35.0], [0.2, 0.1, 0.05]
    out = premium.mixture(a, pa, g, pg, 1.0)
    assert np.isclose(out[2], 40.0) and np.isclose(out[-1], 40.0)  # A cost never falls as the distance grows.

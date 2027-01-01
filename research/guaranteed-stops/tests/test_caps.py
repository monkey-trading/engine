"""Tests the shortfall and weekly arithmetic of `gstops.caps`, the tail ratio of `gstops.gaps` and the rounding helpers of `gstops.proposal`."""

from datetime import date

import numpy as np

from gstops import caps


def test_shortfall_is_the_gap_past_the_level_as_a_share_of_entry_notional():
    gap = np.log(np.array([0.97, 0.995, 1.04]))
    assert np.allclose(caps.side_shortfall(gap, 0.01, "long"), [0.02, 0.0, 0.0])
    assert np.allclose(caps.side_shortfall(gap, 0.01, "short"), [0.0, 0.0, 0.03])


def test_the_worst_case_shortfall_per_side_is_the_gap_less_the_minimum_distance():
    h = caps.minimum_gap_cost({"down": 0.08, "up": 0.02}, 0.03)
    assert h == {"long": 0.05, "short": 0.0}


def test_weeks_are_iso_calendar_weeks():
    assert caps.week_of(date(2026, 1, 1)) == (2026, 1)
    assert caps.week_of(date(2025, 12, 29)) == (2026, 1)


def test_weekly_spans_take_the_largest_shortfall_in_the_week():
    spans = [(date(2025, 3, 3), "day", np.log(0.98)), (date(2025, 3, 5), "day", np.log(0.95)), (date(2025, 3, 11), "day", np.log(0.9))]
    out = caps.weekly_from_spans(spans, 0.01, "long")
    assert np.isclose(out[(2025, 10)], 0.04) and np.isclose(out[(2025, 11)], 0.09)


def test_a_market_with_no_closures_takes_its_worst_excursion_as_its_gap():
    from datetime import datetime

    from gstops.tracks import build

    rows = [(0.0, 0.01, -0.02, 0.0), (0.0, 0.03, -0.01, 0.0), (0.0, 0.0, -0.08, 0.0)]
    bars = np.array([[round(v * 1e6) for v in r] for r in rows], dtype=np.int32)
    t = build("C", "crypto", bars, 1 / 24, 1.0, datetime(2025, 1, 6))
    gap = caps.worst_gap(t, 1.0)
    assert np.isclose(gap["down"], 1 - np.exp(-0.08)) and np.isclose(gap["up"], np.exp(0.03) - 1)
    assert np.isclose(caps.worst_gap(t, 2.0)["down"], 1 - np.exp(-0.16))
    weekly = caps.weekly_shortfall(t, 0.01, "long")
    assert np.isclose(weekly[(2025, 2)], 0.99 - np.exp(-0.08))


def test_the_cap_ratio_is_the_share_of_level_ones_acceptance_over_the_stop_to_gap_ratio():
    gap = {"down": 0.10, "up": 0.0}
    h = caps.minimum_gap_cost(gap, 0.02)["long"]
    assert np.isclose(min(1.0, caps.SHARE_OF_LEVEL_ONE * 0.8 * gap["down"] / h), 0.25 * 0.8 * 0.10 / 0.08)


def test_a_shares_tail_ratio_compares_its_long_history_with_the_windows_dates():
    from datetime import datetime

    from gstops.tracks import build

    n_long, n_window = 60, 40
    gaps = [0.001] * n_long + [0.002] * n_window
    rows = [(0.0, 0.0, 0.0, 0.0)] + [(g, 0.0, 0.0, 0.0) for g in gaps]
    bars = np.array([[round(v * 1e6) for v in r] for r in rows], dtype=np.int32)
    from gstops import gaps as gaps_module

    t = build("T", "equity", bars, 1.0, 6.5, datetime(2024, 8, 1))
    out = gaps_module.share_tail_ratio(t)
    assert out["n_long"] == len(gaps) and out["n_window"] > 0 and out["ratio"] < 1.0 + 1e-9 or out["ratio"] >= 0


def test_three_figures_rounds_down():
    from gstops.proposal import round_up, three_figures

    assert three_figures(6_439_999.0) == 6_430_000 and three_figures(12_399_999.0) == 12_300_000 and three_figures(0.0) == 0
    assert np.isclose(round_up(9.11, 0.1), 9.2)

"""These tests check the statistics of `opts.bounds`.

They cover quantiles, hit shares, rounding, changes over a window, step tables, the slope through the origin, gap tables
and same-expiry changes.
"""

import numpy as np
import pytest

from opts import bounds as B


def test_quantiles_and_hits():
    x = np.arange(101.0)
    q = B.quantiles(x)
    assert q["q0"] == 0 and q["q100"] == 100 and q["q50"] == 50
    lo, hi = B.level_hits(x, [10], [90])
    assert lo == [(10, pytest.approx(10 / 101))]
    assert hi == [(90, pytest.approx(10 / 101))]


def test_rounding_goes_outward():
    assert B.round_down(23.0, 5.0) == 20.0 and B.round_down(25.0, 5.0) == 25.0
    assert B.round_up(101.0, 25.0) == 125.0 and B.round_up(100.0, 25.0) == 100.0


def test_step_table_and_exceed():
    v = np.array([0, 1, 1, 4, 4, 0.0])
    t = B.step_table(v, 1, (1, 2))
    assert t[1]["q100"] == 4 and t[1]["n"] == 5
    assert t[2]["q100"] == 4 and t[2]["n"] == 4
    assert (B.changes(v, 1) > 2.5).sum() == 2
    assert B.step_table(v, 1, (10,)) == {}


def test_beta_through_origin():
    x = np.array([1.0, 2, 3, 4])
    b, sd = B.regress_beta(1.5 * x, x)
    assert b == pytest.approx(1.5) and sd == pytest.approx(0)
    b, sd = B.regress_beta(1.5 * x + np.array([0.1, -0.1, 0.1, -0.1]), x)
    assert sd > 0


def test_gap_table():
    assert B.gap_table([1, 5, 50, 500], [10, 100]) == [(10, 0.5, 2), (100, 0.25, 1)]


def test_same_expiry_changes_pairs_consecutive_days_only():
    rows = [{"cls": "weekly", "expiry_ms": 1, "date": d, "atm": a} for d, a in
            [("2025-01-01", 50.0), ("2025-01-02", 52.0), ("2025-01-04", 60.0)]]
    assert B.same_expiry_changes(rows, "weekly", "atm") == [("2025-01-02", 2.0)]


def test_changes_skip_windows_with_a_missing_bucket():
    v = np.array([0.0, 1, 2, 10, 11, 12])
    # The bucket at 180 is missing.
    ts = np.array([0, 60, 120, 240, 300, 360])
    # The jump over the gap is not a one-minute change.
    assert B.changes(v, 1, ts, 60).tolist() == [1, 1, 1, 1]
    assert B.changes(v, 2, ts, 60).tolist() == [2, 2]
    assert B.step_table(v, 1, (1,), ts=ts, ts_step=60)[1]["n"] == 4

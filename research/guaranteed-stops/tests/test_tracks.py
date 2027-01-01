"""Tests `gstops.tracks`. The tests cover closure kinds, gaps, roll flags and replacement, gap shifts and the dividend add-back."""

from datetime import datetime, timezone

import numpy as np

from gstops.tracks import CLOSED, build, closure_kind, flag_rolls, replace_flagged, shift_gaps

ORIGIN = datetime(2025, 1, 10, 21, tzinfo=timezone.utc)  # The Friday evening after which a weekend closure starts.


def bars(rows):
    """Returns the bar array for rows of (gap, high, low, close) in log units, with `None` for a closed step."""
    return np.array([[CLOSED] * 4 if r is None else [round(v * 1e6) for v in r] for r in rows], dtype=np.int32)


def test_closure_kinds_follow_hours_and_whether_a_saturday_is_inside():
    assert closure_kind(1, False) == "break"
    assert closure_kind(17.5, False) == "overnight"
    assert closure_kind(41.5, False) == "holiday"   # Thanksgiving closes the market from Wednesday's close to Friday's open.
    assert closure_kind(65.5, True) == "weekend"
    assert closure_kind(89.5, True) == "long_weekend"


def test_a_gap_is_the_reopening_open_against_the_last_close():
    # There is an open hour at 21:00 on Friday. The next 50 hours, from Friday 22:00 to Sunday 23:00, are closed.
    # Monday 00:00 UTC then opens 1% lower.
    rows = [(0, 0.001, -0.001, 0.0005)] + [None] * 50 + [(-0.01, 0.0, -0.002, -0.001)]
    t = build("X", "fx", bars(rows), 1 / 24, 1.0, ORIGIN)
    k = int(np.flatnonzero(t.reopen >= 0)[0])
    assert t.reopen[k] == 0 and t.kind[k] == "weekend"
    assert np.isclose(t.open[k] - t.close[0], -0.01)
    assert np.isclose(t.low[k] - t.open[k], -0.002)


def test_consecutive_sessions_of_a_day_grid_are_each_an_overnight_closure():
    rows = [(0, 0.01, -0.01, 0.0), (-0.02, 0.0, -0.01, 0.0), (0.01, 0.0, 0.0, 0.0)]
    t = build("S", "equity", bars(rows), 1.0, 6.5, datetime(2025, 1, 6))
    assert [t.kind[k] for k in (1, 2)] == ["overnight", "overnight"]
    assert np.isclose(t.open[1] - t.close[0], -0.02)


def test_friday_to_monday_on_a_day_grid_is_a_weekend():
    rows = [None] * 4 + [(0.0, 0.0, 0.0, 0.0)] + [None, None] + [(0.01, 0.0, 0.0, 0.0)]  # The sessions are on Friday 2025-01-10 and Monday 2025-01-13, with Saturday and Sunday closed between them.
    t = build("S", "equity", bars(rows), 1.0, 6.5, datetime(2025, 1, 6))
    assert t.kind[7] == "weekend"


def test_a_flagged_gap_takes_the_gap_of_the_nearest_earlier_unflagged_closure_of_its_kind():
    rows = [(0.0, 0.0, 0.0, 0.0)] + [None] * 4
    for g in (0.004, 0.030, -0.002):
        rows += [(g, 0.0, 0.0, 0.0)] + [None] * 4
    t = build("F", "commodity", bars(rows), 1.0, 6.5, datetime(2025, 1, 6))
    ks = [k for k in np.flatnonzero(t.reopen >= 0)]
    for k in ks:
        t.kind[k] = "weekend"
    t.flagged[ks[1]] = True
    replace_flagged(t)
    assert np.isclose(t.open[ks[1]] - t.close[t.reopen[ks[1]]], 0.004)
    assert np.isclose(t.open[ks[2]] - t.close[t.reopen[ks[2]]], -0.002)  # The later gap is unchanged.


def test_flag_rolls_marks_closures_a_roll_window_touches():
    from gstops import rolls

    roll = rolls.roll_days("index", range(2025, 2026))[0]  # The roll is on 2025-03-13, which is 8 days before the third Friday, 2025-03-21.
    origin = datetime(roll.year, roll.month, roll.day, 21, tzinfo=timezone.utc)
    rows = [(0, 0.001, -0.001, 0.0)] + [None] * 50 + [(-0.01, 0.0, 0.0, 0.0)] + [(0.0, 0.0, 0.0, 0.0)] * 4 + [None] * 50 + [(0.002, 0.0, 0.0, 0.0)]
    t = build("US500", "index", bars(rows), 1 / 24, 1.0, origin)
    assert flag_rolls(t, "index") >= 1
    assert t.flagged[np.flatnonzero(t.reopen >= 0)[0]]


def test_shift_gaps_moves_every_level_from_the_step_on():
    rows = [(0.0, 0.01, -0.01, 0.0)] + [None] * 4 + [(0.02, 0.01, -0.01, 0.0), (0.0, 0.0, 0.0, 0.0)]
    t = build("X", "equity", bars(rows), 1.0, 6.5, datetime(2025, 1, 6))
    k = int(np.flatnonzero(t.reopen >= 0)[0])
    before = t.close[-1]
    shift_gaps(t, {k: -0.02})
    assert np.isclose(t.open[k] - t.close[0], 0.0)
    assert np.isclose(t.close[-1], before - 0.02)
    assert np.isclose(t.open[0], 0.0)


def test_flag_rolls_marks_an_overnight_closure_in_a_roll_window_and_not_one_outside():
    from gstops import rolls

    roll = rolls.roll_days("index", range(2025, 2026))[0]
    origin = datetime(roll.year, roll.month, roll.day, 0, tzinfo=timezone.utc)
    rows = [(0, 0.0, 0.0, 0.0)] * 2 + [None] * 10 + [(-0.01, 0.0, 0.0, 0.0)] * 2
    t = build("US500", "index", bars(rows), 1 / 24, 1.0, origin)
    k = int(np.flatnonzero(t.reopen >= 0)[0])
    assert t.kind[k] == "overnight" and flag_rolls(t, "index") == 1 and t.flagged[k]
    far = build("US500", "index", bars(rows), 1 / 24, 1.0, datetime(roll.year, roll.month, roll.day, tzinfo=timezone.utc).replace(month=1 if roll.month != 1 else 2))
    assert flag_rolls(far, "index") == 0


def test_add_back_dividends_takes_the_ex_dividend_drop_out_of_that_days_gap():
    from unittest import mock

    from gstops import shares, tracks

    rows = [(0, 0.0, 0.0, 0.0)] + [None] * 16 + [(-0.011, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0)]
    t = build("XOM", "equity", bars(rows), 1 / 24, 1.0, datetime(2025, 3, 3, 14, tzinfo=timezone.utc))
    k = int(np.flatnonzero(t.reopen >= 0)[0])
    ex = t.stamp[k].date()
    with mock.patch.object(shares, "ex_dividend_fractions", return_value={ex: 0.01}):
        tracks.add_back_dividends(t)
    assert np.isclose(t.open[k] - t.close[t.reopen[k]], -0.011 + np.log1p(0.01))
    assert np.isclose(t.close[-1] - t.close[0], -0.011 + np.log1p(0.01))

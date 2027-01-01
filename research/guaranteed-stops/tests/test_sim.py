"""Tests `gstops.sim`. The tests cover each way that a step triggers a stop, the entries of each mode, and the holds and limits of a stop."""

from datetime import datetime

import numpy as np

from gstops import sim
from gstops.tracks import CLOSED, build

ORIGIN = datetime(2025, 1, 6)


def day_track(rows, origin=ORIGIN):
    bars = np.array([[CLOSED] * 4 if r is None else [round(v * 1e6) for v in r] for r in rows], dtype=np.int32)
    return build("T", "equity", bars, 1.0, 6.5, origin)


def run(track, side, d, last=2):
    """Returns the result for a stop that is opened at the first close and watched to step `last`."""
    return sim.simulate(track, np.array([0]), np.array([last]), side, np.array([d]))


def test_a_gap_through_the_level_costs_the_distance_past_it():
    t = day_track([(0, 0.0, 0.0, 0.0), (-0.03, 0.0, -0.01, 0.0), (0.0, 0.0, 0.0, 0.0)])
    r = run(t, "long", 0.01)
    assert r.cause[0, 0] == sim.GAP
    assert np.isclose(r.shortfall[0, 0], 0.99 - np.exp(-0.03))


def test_a_short_stop_loses_on_a_gap_up():
    t = day_track([(0, 0.0, 0.0, 0.0), (0.04, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0)])
    r = run(t, "short", 0.02)
    assert r.cause[0, 0] == sim.GAP
    assert np.isclose(r.shortfall[0, 0], np.exp(0.04) - 1.02)
    assert run(t, "long", 0.02).cause[0, 0] == 0


def test_a_move_inside_the_session_costs_only_the_quote_overshoot():
    rows = [(0, 0.0, 0.0, 0.0)] + [(0.0, 0.004, -0.004, 0.0)] * 3 + [(0.0, 0.0, -0.011, 0.0)]
    t = day_track(rows)
    entries, limit = np.array([0]), np.array([4])
    r = sim.simulate(t, entries, limit, "long", np.array([0.01]))
    assert r.cause[0, 0] == sim.SESSION
    assert 0 < r.shortfall[0, 0] < 5e-4


def test_a_jump_step_takes_the_whole_excursion_as_one_tick():
    rows = [(0, 0.0, 0.0, 0.0)] + [(0.0, 0.002, -0.002, 0.0)] * 20 + [(0.0, 0.0, -0.08, 0.0)]
    t = day_track(rows)
    r = sim.simulate(t, np.array([0]), np.array([21]), "long", np.array([0.01]))
    assert r.cause[0, 0] == sim.JUMP
    assert np.isclose(r.shortfall[0, 0], 0.99 - np.exp(-0.08))


def test_a_stop_that_is_never_reached_does_not_trigger_and_holds_to_the_limit():
    t = day_track([(0, 0.0, 0.0, 0.0), (0.0, 0.001, -0.001, 0.0), (0.0, 0.001, -0.001, 0.0)])
    r = sim.simulate(t, np.array([0]), np.array([2]), "long", np.array([0.05]))
    assert r.cause[0, 0] == 0 and r.shortfall[0, 0] == 0 and r.days[0, 0] > 0


def test_the_first_trigger_ends_the_stop():
    rows = [(0, 0.0, 0.0, 0.0), (-0.02, 0.0, 0.0, 0.0), (-0.05, 0.0, 0.0, 0.0)]
    r = sim.simulate(day_track(rows), np.array([0]), np.array([2]), "long", np.array([0.01]))
    assert np.isclose(r.shortfall[0, 0], 0.99 - np.exp(-0.02))


def test_a_gap_timed_entry_is_watched_only_to_the_reopening():
    rows = [(0, 0.0, 0.0, 0.0), (-0.001, 0.0, 0.0, 0.0), (-0.05, 0.0, 0.0, 0.0)] + [(0.0, 0.0, 0.0, 0.0)] * 6
    t = day_track(rows)
    entries, limit = sim.entries_for(t, "gap")
    assert (list(entries[:2]), list(limit[:2])) == ([0, 1], [1, 2])
    assert run(t, "long", 0.01, last=1).cause[0, 0] == 0   # the 5% gap is the next night's
    assert run(t, "long", 0.01, last=2).cause[0, 0] == sim.GAP


def test_every_open_step_with_room_to_run_is_an_entry_of_the_average_mode():
    rows = [(0, 0.0, 0.0, 0.0)] * 10
    entries, limit = sim.entries_for(day_track(rows), "all")
    assert list(entries) == [0, 1, 2, 3, 4] and list(limit) == [5, 6, 7, 8, 9]


def test_a_stop_timed_to_a_closure_triggers_at_the_reopening_only_on_the_gap():
    rows = [(0, 0.0, 0.0, 0.0), (-0.002, 0.0, -0.05, 0.0)] + [(0.0, 0.002, -0.002, 0.0)] * 20
    t = day_track(rows)
    entries, limit = np.array([0]), np.array([1])
    assert sim.simulate(t, entries, limit, "long", np.array([0.01])).cause[0, 0] == sim.JUMP
    assert sim.simulate(t, entries, limit, "long", np.array([0.01]), gap_only_last=True).cause[0, 0] == 0


def test_a_short_stop_triggers_on_a_jump_and_on_a_session_move():
    rows = [(0, 0.0, 0.0, 0.0)] + [(0.0, 0.002, -0.002, 0.0)] * 20 + [(0.0, 0.09, 0.0, 0.0)]
    r = sim.simulate(day_track(rows), np.array([0]), np.array([21]), "short", np.array([0.01]))
    assert r.cause[0, 0] == sim.JUMP and np.isclose(r.shortfall[0, 0], np.exp(0.09) - 1.01)
    rows = [(0, 0.0, 0.0, 0.0)] + [(0.0, 0.004, -0.004, 0.0)] * 3 + [(0.0, 0.011, 0.0, 0.0)]
    r = sim.simulate(day_track(rows), np.array([0]), np.array([4]), "short", np.array([0.01]))
    assert r.cause[0, 0] == sim.SESSION and 0 < r.shortfall[0, 0] < 5e-4


def test_earnings_entries_are_the_sessions_before_a_flagged_gap():
    rows = [(0, 0.0, 0.0, 0.0)] * 4 + [(-0.06, 0.0, 0.0, 0.0)] + [(0.0, 0.0, 0.0, 0.0)] * 6
    from datetime import datetime

    bars = np.array([[round(v * 1e6) for v in r] for r in rows], dtype=np.int32)
    earnings = np.zeros(len(rows), dtype=bool)
    earnings[4] = True
    t = build("T", "equity", bars, 1.0, 6.5, datetime(2025, 1, 6), earnings=earnings)
    entries, limit = sim.entries_for(t, "earnings")
    assert list(entries) == [3] and list(limit) == [4]

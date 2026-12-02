from datetime import date, datetime

import numpy as np

from gstops import events, io, tracks
from gstops.tracks import CLOSED, build

DAY = [0, 1000, -1000, 0]


def share_track(first_day: date, gaps_bps: dict[int, float], earnings: set[int], n: int = 20):
    """A daily share track with a session every day; `gaps_bps` gives the log gap (in bps) at a session index."""
    grid = np.array([[round(gaps_bps.get(i, 0.0) * 100), 1000, -1000, 0] for i in range(n)], dtype=np.int32)
    flags = np.zeros(n, dtype=bool)
    flags[list(earnings)] = True
    return build("T", "equity", grid, 1.0, 6.5, first_day, earnings=flags)


def test_earnings_window_skips_the_first_session_and_splits_history_from_window():
    # sessions from 2024-10-21: index 0 is the grid's first (no session before it), 3 is before the window
    # (starts 2024-10-28), 10 and 15 are inside it
    t = share_track(date(2024, 10, 21), {0: -9000.0, 3: 200.0, 10: -600.0, 15: 400.0}, {0, 3, 10, 15})
    (row,) = events.earnings_window([t])
    assert row["releases"] == 3 and row["window_releases"] == 2
    assert np.isclose(row["mean_abs_gap_bps"], 400.0) and np.isclose(row["window_mean_abs_gap_bps"], 500.0)
    assert np.isclose(row["window_over_history"], 1.25)


def test_largest_gaps_takes_the_window_closures_by_size_and_leaves_out_breaks():
    # 25 hourly steps with a 1-hour break after step 4 (a futures' daily break) and a weekend-sized closure after step 14
    rows = []
    for i in range(60):
        rows.append([CLOSED] * 4 if i in (5, *range(15, 40)) else DAY)
    rows[6] = [-30000, 1000, -1000, 0]    # after a 1-hour break: not a closure gap
    rows[40] = [-20000, 1000, -1000, 0]   # after the 25-hour closure: a closure gap
    rows[3] = [50000, 1000, -1000, 0]     # inside a session: not a closure gap
    t = build("T", "fx", np.array(rows, dtype=np.int32), 1 / 24, 1.0, datetime(2025, 1, 6))
    out = events.largest_gaps(t)
    assert [e["step"] for e in out] == [40] and np.isclose(out[0]["hourly_gap_bps"], -200.0)
    t.stamp = [datetime(2020, 1, 1)] * len(t.stamp)   # before the window
    assert events.largest_gaps(t) == []


def test_repriced_gives_the_committed_row_with_no_gap_changed_and_moves_with_a_removed_gap():
    hourly = next(t for t in tracks.hourly_tracks() if t.symbol == "MSFT")
    stops_rows, tail = io.read_rows("stops.csv"), io.read_rows("tail_ratio.csv")
    sigma = {r["symbol"]: r["sigma_gap_bps"] / 1e4 for r in io.read_rows("gap_sigma.csv")}
    committed = next(r for r in io.read_rows("premium.csv") if r["symbol"] == "MSFT")
    before = hourly.close.copy()
    same = events.repriced("MSFT", hourly, {}, stops_rows, tail, sigma)
    assert same["min_distance_bps"] == committed["min_distance_bps"] and np.isclose(same["premium_bps"], committed["premium_bps"], rtol=1e-5)
    largest = events.largest_gaps(hourly)[0]
    gap = events.closure_gaps(hourly)[largest["step"]]
    moved = events.repriced("MSFT", hourly, {largest["step"]: -gap}, stops_rows, tail, sigma)
    assert moved["min_distance_bps"] < committed["min_distance_bps"]
    assert np.array_equal(hourly.close, before, equal_nan=True)   # the caller's track is not changed

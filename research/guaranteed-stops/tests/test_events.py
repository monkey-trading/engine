"""Tests the helpers of `gstops.events` that find a share's largest closure gaps and price its row again without them."""

from datetime import date, datetime, timedelta

import numpy as np

from gstops import events, io, tracks
from gstops.tracks import CLOSED, build

DAY = [0, 1000, -1000, 0]


def share_track(first_day: date, gaps_bps: dict[int, float], earnings: set[int], n: int = 20):
    """Returns a daily share track that has a session on every day.

    The dictionary `gaps_bps` maps a session index to the log gap of that session in bps. The indexes in `earnings`
    are flagged as earnings releases.
    """
    grid = np.array([[round(gaps_bps.get(i, 0.0) * 100), 1000, -1000, 0] for i in range(n)], dtype=np.int32)
    flags = np.zeros(n, dtype=bool)
    flags[list(earnings)] = True
    return build("T", "equity", grid, 1.0, 6.5, first_day, earnings=flags)


def test_earnings_window_skips_the_first_session_and_splits_history_from_window():
    # The sessions start on 2024-10-21. Index 0 is the grid's first session, which has no session before it. Index 3
    # is before the window, which starts on 2024-10-28. Indexes 10 and 15 are inside the window.
    t = share_track(date(2024, 10, 21), {0: -9000.0, 3: 200.0, 10: -600.0, 15: 400.0}, {0, 3, 10, 15})
    (row,) = events.earnings_window([t])
    assert row["releases"] == 3 and row["window_releases"] == 2
    assert np.isclose(row["mean_abs_gap_bps"], 400.0) and np.isclose(row["window_mean_abs_gap_bps"], 500.0)
    assert np.isclose(row["window_over_history"], 1.25)


def hourly_track(closures: list[tuple[int, float]]):
    """Returns a track of 3 open hours, followed by one closure for each pair of closed hours and gap in bps.

    Each closure is followed by 3 open hours, and the first of them has the gap.
    """
    rows = [DAY] * 3
    for hours, gap in closures:
        rows += [[CLOSED] * 4] * hours + [[round(gap * 100), 1000, -1000, 0]] + [DAY] * 2
    return build("T", "fx", np.array(rows, dtype=np.int32), 1 / 24, 1.0, datetime(2025, 1, 6))


def test_largest_gaps_ranks_window_closures_by_size_and_pairs_each_with_the_daily_gap():
    # The 1-hour closure is a futures' daily break, not a closure. The order by signed gap would be +150, +60 and +10,
    # which differs from the order by size.
    t = hourly_track([(25, -200.0), (25, 150.0), (1, -300.0), (25, -40.0), (25, 60.0), (25, 10.0)])
    out = events.largest_gaps(t)
    assert [round(e["hourly_gap_bps"]) for e in out] == [-200, 150, 60] and len(out) == events.LARGEST
    assert all(np.isnan(e["daily_gap_bps"]) for e in out)
    daily_gaps = {(date.fromisoformat(e["date"]) - date(2025, 1, 6)).days: g for e, g in zip(out, (-230.0, 170.0, 90.0), strict=True)}
    paired = events.largest_gaps(t, share_track(date(2025, 1, 6), daily_gaps, set(), n=14))
    assert [round(e["daily_gap_bps"]) for e in paired] == [-230, 170, 90]
    t.stamp = [datetime(2020, 1, 1) + (x - t.stamp[0]) for x in t.stamp]   # Move the track to dates before the window.
    assert events.largest_gaps(t) == []


def test_gap_sensitivity_removes_each_largest_gap_and_then_all_of_them(monkeypatch):
    seen = []
    monkeypatch.setattr(events, "repriced", lambda symbol, track, deltas, *rest: seen.append(deltas) or {"min_distance_bps": 1, "premium_bps": 2, "max_distance_bps": 3})
    monkeypatch.setattr(events.io, "read_rows", lambda name: [{"symbol": "T", "sigma_gap_bps": 1.0}])
    t = hourly_track([(25, -200.0), (25, 300.0), (25, 10.0), (25, -20.0)])
    gaps = events.closure_gaps(t)
    largest = events.largest_gaps(t)
    out = events.gap_sensitivity("T", t, largest)
    assert [r["gaps_changed"] for r in out] == [0, 1, 1, 1, 3]
    assert out[0]["scenario"] == "committed" and out[-1]["scenario"] == f"without the {events.LARGEST} largest"
    assert seen[0] == {} and [list(d) for d in seen[1:4]] == [[e["step"]] for e in largest]
    assert all(d[e["step"]] == -gaps[e["step"]] for d, e in zip(seen[1:4], largest, strict=True))
    assert seen[4] == {e["step"]: -gaps[e["step"]] for e in largest}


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
    assert np.array_equal(hourly.close, before, equal_nan=True)   # The caller's track is not changed.


def test_the_window_is_closed_at_both_ends_and_a_release_after_it_counts_only_in_the_history():
    first = date.fromisoformat(str(events.WINDOW[0])) - timedelta(days=2)
    at = lambda d: (date.fromisoformat(str(d)) - first).days  # The session index of a calendar day.
    low, high = at(events.WINDOW[0]), at(events.WINDOW[1])
    # The releases are on the day before the window, on each end of the window, and on the day after it. Each has its own size.
    gaps = {low - 1: 100.0, low: 200.0, high: 300.0, high + 1: 1000.0}
    t = share_track(first, gaps, set(gaps), n=high + 5)
    (row,) = events.earnings_window([t])
    assert row["releases"] == 4 and row["window_releases"] == 2  # Both ends of the window count as inside it.
    assert np.isclose(row["window_mean_abs_gap_bps"], 250.0) and np.isclose(row["mean_abs_gap_bps"], 400.0)


def test_largest_gaps_keeps_closures_on_both_window_endpoints_and_drops_those_outside_it():
    start = datetime.combine(events.WINDOW[0] - timedelta(days=3), datetime.min.time())
    days = (events.WINDOW[1] - events.WINDOW[0]).days + 6
    rows = [DAY] * (24 * days)
    placed = {events.WINDOW[0] - timedelta(days=1): -100.0, events.WINDOW[0]: 200.0, events.WINDOW[1]: -300.0, events.WINDOW[1] + timedelta(days=1): 1000.0}
    for d, gap in placed.items():  # Each gap follows a 13-hour closure that reopens at noon of the day.
        k = int((datetime.combine(d, datetime.min.time()) - start).total_seconds() // 3600) + 12
        rows[k - 13:k] = [[CLOSED] * 4] * 13
        rows[k] = [round(gap * 100), 1000, -1000, 0]
    t = build("T", "fx", np.array(rows, dtype=np.int32), 1 / 24, 1.0, start)
    assert sorted(round(g * 1e4) for g in events.closure_gaps(t).values()) == [-300, -100, 200, 1000]  # All four gaps are closures.
    out = events.largest_gaps(t)
    assert [(e["date"], round(e["hourly_gap_bps"])) for e in out] == [(str(events.WINDOW[1]), -300), (str(events.WINDOW[0]), 200)]

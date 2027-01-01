"""Tests the selector, the stage and the report section of the events stage."""

import csv
import shutil

import pytest

from gstops import events, io, report, stages
from gstops.common import RESULTS


def test_the_selector_returns_the_named_markets_hourly_track_then_its_daily_one():
    for symbol in ("MSFT", "AAPL"):
        hourly, daily = events.market_tracks(symbol)
        assert hourly.symbol == daily.symbol == symbol
        assert hourly.step_days < 1.0 <= daily.step_days  # The hourly track comes first.
    assert events.market_tracks("MSFT")[0].close[0] != events.market_tracks("AAPL")[0].close[0]  # The two markets do not share a track.


def test_the_selector_refuses_a_market_without_both_tracks():
    with pytest.raises(StopIteration):
        events.market_tracks("BTC-USD")  # A crypto market has an hourly track and no daily share track.


@pytest.fixture
def results(tmp_path, monkeypatch):
    for name in ("stops.csv", "tail_ratio.csv", "gap_sigma.csv"):
        shutil.copy(RESULTS / name, tmp_path / name)
    monkeypatch.setattr(io, "RESULTS", tmp_path)
    return tmp_path


def test_the_events_stage_writes_the_checked_shares_rows_with_its_symbol_first_and_no_step(results):
    stages.stage_events()
    with (results / "largest_gaps.csv").open() as fh:
        reader = csv.DictReader(fh)
        rows = list(reader)
    assert reader.fieldnames == ["symbol", "date", "hourly_gap_bps", "daily_gap_bps"]  # The file has no step column.
    assert len(rows) == events.LARGEST and {r["symbol"] for r in rows} == {stages.CHECKED_SHARE}
    assert all(abs(float(a["hourly_gap_bps"])) >= abs(float(b["hourly_gap_bps"])) for a, b in zip(rows, rows[1:]))
    sens = io.read_rows("gap_sensitivity.csv")
    assert {r["symbol"] for r in sens} == {stages.CHECKED_SHARE} and sens[0]["scenario"] == "committed"
    assert {r["symbol"] for r in io.read_rows("earnings_window.csv")} >= {stages.CHECKED_SHARE}
    committed = {name: (RESULTS / name).read_text() for name in ("largest_gaps.csv", "gap_sensitivity.csv", "earnings_window.csv")}
    assert {name: (results / name).read_text() for name in committed} == committed  # The committed results are this stage's output.


def test_the_events_section_renders_each_table_from_its_file(tmp_path, monkeypatch):
    monkeypatch.setattr(io, "RESULTS", tmp_path)
    io.write_rows("earnings_window.csv", [{"symbol": "T", "releases": 40, "mean_abs_gap_bps": 400.4, "window_releases": 8, "window_mean_abs_gap_bps": 650.6,
                                           "window_over_history": 1.625}])
    io.write_rows("largest_gaps.csv", [{"symbol": "T", "date": "2026-07-30", "hourly_gap_bps": 1110.78, "daily_gap_bps": 1144.6}])
    io.write_rows("gap_sensitivity.csv", [{"symbol": "T", "scenario": "committed", "gaps_changed": 0, "min_distance_bps": 750, "premium_bps": 178.937,
                                           "max_distance_bps": 1000}])
    out = report.events_section()
    assert "## Earnings gaps in the window against the history" in out and "## The checked share's largest gaps in the window" in out
    assert "| T | 40 | 400 | 8 | 651 | 1.62 |" in out  # The cells are the releases, the mean, the releases in the window, the window's mean and the ratio.
    assert "| T | 2026-07-30 | 1111 | 1145 |" in out  # The hourly column comes before the daily one.
    assert "| T | committed | 0 | 750 | 178.9 | 1000 |" in out

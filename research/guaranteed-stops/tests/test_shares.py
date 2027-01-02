"""Tests the share grid builders of `gstops.shares`. The tests cover split and dividend adjustment, the session of an earnings release and the committed grid."""

from datetime import UTC, date, datetime

import numpy as np

from gstops import shares


def test_a_split_that_the_series_did_not_adjust_is_taken_out_of_the_gap():
    assert np.isclose(shares.adjust_split(np.log(0.25) + 0.01, 4, 1), 0.01)  # A 4-for-1 split, in raw prices.
    assert np.isclose(shares.adjust_split(0.012, 4, 1), 0.012)               # The gap is already split-adjusted.


def test_a_dividend_is_not_a_gap():
    raw = {"days": [date(2025, 3, 3), date(2025, 3, 4)], "open": [100.0, 99.0], "high": [101.0, 100.0], "low": [99.0, 98.0],
           "close": [100.0, 99.5], "dividends": {date(2025, 3, 4): 1.0}, "splits": {}}
    assert shares.bars(raw)[date(2025, 3, 4)][0] == 0


def test_a_raw_split_in_the_bars_is_taken_out_of_the_gap():
    raw = {"days": [date(2025, 3, 3), date(2025, 3, 4)], "open": [100.0, 25.2], "high": [101.0, 26.0], "low": [99.0, 25.0],
           "close": [100.0, 25.5], "dividends": {}, "splits": {date(2025, 3, 4): (4, 1)}}
    assert abs(shares.bars(raw)[date(2025, 3, 4)][0]) < 0.01 * 1e6


def test_a_release_gaps_into_the_first_session_that_opens_after_it_was_accepted():
    sessions = [date(2025, 1, 29), date(2025, 1, 30), date(2025, 1, 31), date(2025, 2, 3)]
    after_close = datetime(2025, 1, 30, 21, 5, tzinfo=UTC)          # This is 16:05 in New York.
    before_open = datetime(2025, 1, 30, 12, 0, tzinfo=UTC)          # This is 07:00 in New York.
    during = datetime(2025, 1, 30, 16, 0, tzinfo=UTC)               # This is 11:00 in New York.
    friday_evening = datetime(2025, 1, 31, 22, 0, tzinfo=UTC)
    assert shares.release_session(after_close, sessions) == date(2025, 1, 31)
    assert shares.release_session(before_open, sessions) == date(2025, 1, 30)
    assert shares.release_session(during, sessions) == date(2025, 1, 31)
    assert shares.release_session(friday_evening, sessions) == date(2025, 2, 3)


def test_session_day_uses_new_york_time():
    assert shares.session_day(int(datetime(2025, 1, 30, 14, 30, tzinfo=UTC).timestamp())) == date(2025, 1, 30)
    assert shares.session_day(int(datetime(2025, 1, 31, 1, 0, tzinfo=UTC).timestamp())) == date(2025, 1, 30)


def test_ex_dividend_fraction_is_the_dividend_over_the_previous_close():
    raw = {"days": [date(2025, 3, 3), date(2025, 3, 4)], "close": [100.0, 99.0], "dividends": {date(2025, 3, 4): 0.5}}
    assert shares.dividend_fractions(raw) == {date(2025, 3, 4): 0.005}


def test_committed_ex_dividend_dates_match_the_grid():
    fractions = shares.ex_dividend_fractions("XOM")
    assert 30 <= len(fractions) <= 50 and all(0 < f < 0.03 for f in fractions.values())


def test_the_committed_grid_flags_about_four_releases_a_year_for_a_typical_share():
    grid, earn, names = shares.load()
    n = earn[:, names.index("AAPL")].sum()
    assert 38 <= n <= 46
    assert (grid[:, 0, 0] != shares.CLOSED).sum() > 2600

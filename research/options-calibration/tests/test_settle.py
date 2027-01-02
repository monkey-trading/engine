"""These tests check `opts.settle`, which compares the settlement average with a single print on one-minute candles.
"""

import numpy as np
import pytest

from opts import settle


def minutes(n, start=7 * 3600 + 20 * 60):
    return start + 60 * np.arange(n)


def test_settlement_index_is_the_minute_starting_at_eight():
    ts = minutes(120)
    idx = settle.settlement_times(ts)
    assert len(idx) == 1 and ts[idx[0]] % 86_400 == 8 * 3600


def test_average_of_a_ramp_is_below_the_final_print():
    ts = minutes(120)
    close = 100.0 + np.arange(120)
    single, avg, keep = settle.average_and_print(close, ts, settle.settlement_times(ts))
    i = keep[0]
    assert single[0] == close[i - 1]
    assert avg[0] == pytest.approx(close[i - 30:i].mean())
    assert single[0] - avg[0] == pytest.approx(14.5)


def test_windows_with_gaps_are_skipped():
    ts = minutes(120)
    # A minute is missing inside the window.
    ts[20] += 60
    _, _, keep = settle.average_and_print(100.0 + np.arange(120), ts, settle.settlement_times(ts))
    assert len(keep) == 0


def test_payoff_gap_and_flips():
    single, avg = np.array([101.0, 99.0]), np.array([99.5, 100.5])
    r = settle.payoff_gap(single, avg, (0.0,), 100.0)
    # The option is in the money on one measure and not on the other, both times.
    assert r[("call", 0.0)]["flip"] == 1.0
    assert r[("call", 0.0)]["mean_abs"] == pytest.approx(0.0075)
    assert r[("put", 0.0)]["mean_abs"] == pytest.approx(0.0075)
    far = settle.payoff_gap(single, avg, (0.5,), 100.0)
    assert far[("call", 0.5)]["mean_abs"] == 0.0 and far[("call", 0.5)]["flip"] == 0.0


def test_bad_quote_shift_dilutes_over_the_window():
    s, a = settle.bad_quote_shift(0.10, 2, 18)
    assert s == pytest.approx(0.05) and a == pytest.approx(0.05 * 18 / 1800)
    assert settle.bad_quote_shift(0.10, 2, 99999)[1] == pytest.approx(0.05)

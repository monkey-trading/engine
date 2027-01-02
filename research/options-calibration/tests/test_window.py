"""These tests check `opts.window`, which measures the settlement average of a binary bet.

They cover the expiry indices, the complete windows, the lag of the average, how often it changes a bet's answer, and
the shift that a bad minute causes. They also cover the half-life reference and the cost of sweeping an order book.
"""

import numpy as np
import pytest

from opts import window as W


def minutes(n, start=0):
    return start + 60 * np.arange(n)


def test_expiry_indices_by_kind():
    # 1970-01-02 at 08:00 is a Friday.
    ts = minutes(3 * 1440 + 100, start=0)
    assert len(W.expiry_indices(ts, "hourly")) == 3 * 24 + 2
    d = W.expiry_indices(ts, "daily")
    assert all((ts[i] // 60) % 1440 == 480 for i in d) and len(d) == 3
    w = W.expiry_indices(ts, "weekly")
    assert len(w) == 1 and ts[w[0]] == 86_400 + 8 * 3600


def test_last_and_average_of_a_ramp():
    c = np.arange(100.0)
    last, avg = W.last_and_average(c, np.array([50]), 10)
    assert last[0] == 49.0 and avg[0] == pytest.approx(44.5)


def test_gap_quantiles_zero_for_a_flat_series():
    c = np.full(100, 7.0)
    last, avg = W.last_and_average(c, np.array([50, 60]), 10)
    assert W.gap_quantiles(last, avg)["max"] == 0.0


def test_complete_windows_skip_gaps():
    ts = minutes(100)
    # A minute is missing between indices 40 and 41.
    ts[41:] += 60
    assert list(W.complete_windows(ts, np.array([30, 50, 80]), 20)) == [30, 80]


def test_the_half_life_reference_is_the_close_of_the_minute_that_ends_then():
    # Candles are keyed by their opening time. An expiry at 01:00 is the candle that opens then, and the last print is
    # the close of the 00:59 candle. The index half an hour before is the close of the candle that opens at 00:29,
    # which ends at 00:30.
    ts = minutes(180)
    close = np.arange(180.0)
    idx = np.array([int(np.nonzero(ts == 3600)[0][0])])
    assert close[idx[0] - 1] == 59.0 and ts[idx[0] - 1] == 3540
    assert float(W.half_life_reference(close, idx, 60)[0]) == 29.0 and ts[idx[0] - 31] == 29 * 60


def test_flip_share_is_zero_far_from_the_money_and_positive_near_it():
    rng = np.random.default_rng(1)
    c = 100 * np.exp(np.cumsum(rng.normal(0, 0.001, 200_000)))
    idx = np.arange(120, 200_000, 60)
    sd = 0.001 * np.sqrt(30)
    f = W.flip_share(c, idx, 60, 10, (0.0, 6.0), sd)
    assert f[0.0] > 0.01 and f[6.0] == 0.0
    long = W.flip_share(c, idx, 60, 30, (0.0,), sd)
    # A longer average disagrees with the last print more often.
    assert long[0.0] > f[0.0]


def test_bad_minute_shift_dilutes_with_the_window_and_the_sources():
    assert W.bad_minute_shift(0.02, 2, 1) == pytest.approx(0.01)
    assert W.bad_minute_shift(0.02, 2, 10) == pytest.approx(0.001)


def test_sweep_cost_grows_with_depth_and_counts_the_round_trip():
    asks = [(100.1, 1.0), (100.2, 2.0), (101.0, 10.0)]
    n1, c1 = W.sweep(asks, 100.0, 15)
    assert n1 == pytest.approx(100.1)
    assert c1 == pytest.approx(2 * 0.1 * 1.0)
    n2, c2 = W.sweep(asks, 100.0, 25)
    assert n2 == pytest.approx(100.1 + 200.4) and c2 == pytest.approx(2 * (0.1 + 0.4))
    assert W.sweep(asks, 100.0, 0.5) == (0.0, 0.0)

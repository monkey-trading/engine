"""These tests check the pure statistics of `opts.shortvol`.

They cover the buckets, the ATM estimate, the pooled shape, the tail table, the volatility multiplier, the tail floors
and the windows of returns.
"""

import numpy as np
import pytest

from opts import shortvol as S


def test_bucket_edges():
    assert S.bucket_of(0.2) == 0 and S.bucket_of(0.5) == 1 and S.bucket_of(5.9) == 4 and S.bucket_of(23.9) == 7
    assert S.bucket_of(24.0) == -1 and S.bucket_of(-1) == -1


def test_atm_estimate_recovers_a_flat_level_and_ignores_the_wings():
    rng = np.random.default_rng(1)
    t = 2 / 8760
    k = 100.0 * np.exp(rng.uniform(-0.02, 0.02, 200))
    iv = np.where(np.abs(np.log(k / 100)) < 0.007, 50.0 + rng.normal(0, 0.5, 200), 90.0)
    a = S.atm_estimate(k, np.full(200, 100.0), iv, np.full(200, t), np.ones(200))
    assert a is not None and a[0] == pytest.approx(50.0, abs=1.0)


def test_atm_estimate_needs_trades_near_the_money_on_two_strikes():
    t = np.full(10, 1 / 8760)
    assert S.atm_estimate(np.full(10, 100.0), np.full(10, 100.0), np.full(10, 50.0), t, np.ones(10)) is None
    assert S.atm_estimate([100, 101], [100, 100], [50, 50], [t[0]] * 2, [1, 1]) is None


def test_pooled_shape_recovers_skew_and_curvature():
    rng = np.random.default_rng(2)
    m = rng.uniform(-2, 2, 4000)
    dev = -3.0 * m + 2.0 * m * m + rng.normal(0, 1, 4000)
    s, c, n = S.pooled_shape(m, dev)
    assert s == pytest.approx(-3.0, abs=0.2) and c == pytest.approx(2.0, abs=0.2) and n == 4000


def test_tail_table_of_a_normal_matches_the_normal():
    z = np.random.default_rng(3).standard_normal(400_000)
    for r in S.tail_table(z, (1.0, 2.0, 3.0)):
        assert r["up"] == pytest.approx(r["normal_one_side"], rel=0.1)
        assert r["down"] == pytest.approx(r["normal_one_side"], rel=0.1)


def test_vol_multiplier_of_a_scaled_normal_is_the_scale():
    z = 1.3 * np.random.default_rng(4).standard_normal(200_000)
    assert S.vol_multiplier(z, 0.99) == pytest.approx(1.3, rel=0.02)
    assert S.vol_multiplier(np.random.default_rng(5).standard_normal(200_000), 0.9) == pytest.approx(1.0, rel=0.02)


def test_tail_floors_never_rise_and_round_up_to_a_tick():
    rows = [{"k": 1.0, "up": 0.1, "down": 0.12}, {"k": 2.0, "up": 0.0123, "down": 0.01}, {"k": 3.0, "up": 0.02, "down": 0.0}, {"k": 4.0, "up": 0.0, "down": 0.0}]
    f = S.tail_floors(rows, "down", margin=1.0, tick=0.001)
    assert f[0] == (1.0, 0.12) and f[1] == (2.0, pytest.approx(0.01))
    f = S.tail_floors(rows, "up", margin=1.0, tick=0.001)
    assert f[0] == (1.0, 0.1) and f[1] == (2.0, pytest.approx(0.013))
    # A higher share at the larger `k` is held at the share before it.
    assert f[2][1] == f[1][1]
    # A floor is never below a tick.
    assert f[3][1] == 0.001


def test_windows_sum_skips_windows_with_a_gap():
    r = np.array([1.0, 1.0, np.nan, 1.0, 1.0, 1.0])
    s, idx = S.windows_sum(r, 2)
    assert list(idx) == [0, 3, 4] and list(s) == [2.0, 2.0, 2.0]

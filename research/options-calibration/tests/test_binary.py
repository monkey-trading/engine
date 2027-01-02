"""These tests check the binary maths of `opts.binary`.

They cover the price, the effective life, the delta, the tail floors, the strike ladder and the lag spread.
"""

import math

import numpy as np
import pytest

from opts import binary as B
from opts.house import ncdf


def test_flat_smile_price_is_the_risk_neutral_probability_of_the_money():
    # With no carry, the probability of settling at or above the strike is `N(d2)`, where `d2 = (ln(S/K) - s^2/2) / s`.
    s = 0.5 * math.sqrt(1 / 365)
    p = B.price(100.0, 100.0, 50.0, 0.0, 0.0, 1 / 365)
    assert float(p) == pytest.approx(float(ncdf(-s / 2)), abs=1e-9)
    assert float(B.price(100.0, 80.0, 50.0, 0.0, 0.0, 1 / 365)) > 0.99
    assert float(B.price(100.0, 125.0, 50.0, 0.0, 0.0, 1 / 365)) < 0.01


def test_price_falls_with_strike_and_is_a_probability():
    k = np.linspace(80, 125, 60)
    p = B.price(100.0, k, 60.0, -4.0, 3.0, 0.02)
    assert np.all((p >= 0) & (p <= 1))
    assert np.all(np.diff(p) <= 1e-12)


def test_negative_skew_raises_the_yes_price_of_a_strike_below_the_money():
    # With a negative skew, the yes price of a strike below the money is higher than on a flat smile.
    flat = float(B.price(100.0, 90.0, 60.0, 0.0, 0.0, 0.05))
    skewed = float(B.price(100.0, 90.0, 60.0, -6.0, 0.0, 0.05))
    assert skewed > flat


def test_price_is_minus_the_derivative_of_a_call_with_respect_to_strike():
    # The binary price is the limit of a call spread, priced on the same smile.
    def call(k):
        te = 0.04
        m = float(np.clip(math.log(k / 100.0) / (0.6 * math.sqrt(te)), -3, 3))
        sig = (60.0 - 4.0 * m + 3.0 * m * m) / 100.0
        s = sig * math.sqrt(te)
        d1 = (math.log(100.0 / k) + 0.5 * s * s) / s
        return 100.0 * float(ncdf(d1)) - k * float(ncdf(d1 - s))

    h = 1e-3
    fd = -(call(105.0 + h) - call(105.0 - h)) / (2 * h)
    assert float(B.price(100.0, 105.0, 60.0, -4.0, 3.0, 0.04)) == pytest.approx(fd, abs=2e-4)


def test_averaging_shortens_the_effective_life():
    assert float(B.t_eff(1.0, 0.0)) == 1.0
    assert float(B.t_eff(1.0, 0.3)) == pytest.approx(0.8)
    # A window cannot exceed the life, so a window of 5 over a life of 1 averages the whole life, which leaves a third
    # of it.
    assert float(B.t_eff(1.0, 5.0)) == pytest.approx(1.0 / 3.0)
    # Averaging shortens the life, so the probability of settling above a strike that is above the index falls.
    far_last = float(B.price(100.0, 103.0, 50.0, 0, 0, 1 / 365))
    far_avg = float(B.price(100.0, 103.0, 50.0, 0, 0, 1 / 365, 0.3 / 365))
    assert far_avg < far_last


def test_delta_is_largest_at_the_money_near_expiry():
    d = [float(B.delta_per_bp(100.0, 100.0, 50.0, 0, 0, t)) for t in (1 / 8760, 1 / 365, 7 / 365)]
    assert d[0] > d[1] > d[2] > 0


def test_tail_floor_lifts_the_longshot_and_caps_the_favourite_each_by_its_own_side():
    floors = {"up": [(2.0, 0.02), (3.0, 0.005), (4.0, 0.001)], "down": [(2.0, 0.03), (3.0, 0.01), (4.0, 0.002)]}
    # Above the index, the up table applies.
    assert float(B.floored(0.0001, 3.5, floors)) == pytest.approx(0.003)
    # Below the index, the down table applies.
    assert float(B.floored(0.9999, -3.5, floors)) == pytest.approx(1 - 0.006)
    assert float(B.floored(0.4, 0.2, floors)) == pytest.approx(0.4)
    assert float(B.floored(0.5, 0.0, floors)) == 0.5
    # Past the table, the last floor holds.
    assert float(B.floored(0.0, 9.0, floors)) == pytest.approx(0.001)


def test_round_step_picks_the_nearest_round_number_in_log_distance():
    assert B.round_step(140) == 100.0
    assert B.round_step(170) == 200.0
    assert B.round_step(240) == 250.0
    assert B.round_step(380) == 500.0
    assert B.round_step(0.9) == 1.0 and B.round_step(7.0) == 5.0
    with pytest.raises(ValueError):
        B.round_step(0.0)


def test_ladder_is_round_numbers_around_the_index():
    k = B.ladder(60_130.0, 250.0, 3)
    assert k == [59_250.0, 59_500.0, 59_750.0, 60_000.0, 60_250.0, 60_500.0, 60_750.0]
    assert len(k) == 7 and k[3] <= 60_130.0 < k[4]


def test_lag_spread_is_twice_delta_times_lag():
    # The spread is a width, and half of it is paid on the way in.
    assert float(B.lag_spread(0.04, 1.68)) == pytest.approx(2 * 0.0672)


def test_floors_blend_by_the_log_of_the_life_left():
    def t(x):
        return {"up": [(2.0, x)], "down": [(2.0, x)]}

    tables = {"hourly": t(0.10), "daily": t(0.05), "weekly": t(0.02)}
    got = B.floored_by_life(np.zeros(5), np.full(5, 2.0), [0.5, 1.0, 24.0, 168.0, 400.0], tables)
    # The blend is held at the ends, and each table applies at its own life.
    assert list(got) == pytest.approx([0.10, 0.10, 0.05, 0.02, 0.02])
    # A life of the square root of 24 hours is half way between an hour and a day in the logarithm.
    mid = float(B.floored_by_life(0.0, 2.0, 24.0 ** 0.5, tables))
    assert mid == pytest.approx(0.075)
    wh, wd, ww = B.life_weights([1.0, 5.0, 24.0, 60.0, 168.0])
    assert np.allclose(wh + wd + ww, 1.0) and np.all(np.diff(wh) <= 0) and np.all(np.diff(ww) >= 0)


def test_a_floored_price_moves_smoothly_as_the_life_runs_out():
    floors = {h: {"up": [(1.0, 0.18), (3.0, 0.02)], "down": [(1.0, 0.17), (3.0, 0.02)]} for h in ("daily", "weekly")}
    floors["hourly"] = {"up": [(1.0, 0.15), (3.0, 0.04)], "down": [(1.0, 0.15), (3.0, 0.04)]}
    life = np.linspace(1.0, 200.0, 800)
    p = B.floored_by_life(np.zeros_like(life), np.full_like(life, 2.5), life, floors)
    # The price has no step as the life crosses a day or a week.
    assert np.abs(np.diff(p)).max() < 0.0015


def test_a_yes_price_never_rises_with_the_strike_across_a_floor():
    floors = {"up": [(1.0, 0.175), (2.0, 0.059)], "down": [(1.0, 0.169), (2.0, 0.060)]}
    z = np.linspace(-3, 3, 601)
    k = np.exp(z * 0.01)
    p = B.price(1.0, k, 25.0, 0.0, 0.0, 1 / 8760)
    q = B.floored(p, z, floors)
    # No strike is dearer than a lower strike.
    assert np.all(np.diff(q) <= 1e-12)
    # At the money, the unfloored price stands.
    assert float(q[300]) == pytest.approx(0.5, abs=0.01)


def test_a_median_price_is_one_half_at_the_strike_where_the_risk_neutral_price_is_a_little_less():
    at = dict(spot=100.0, strike=100.0, atm=60.0, skew=0.0, curv=0.0, t_years=7 / 365)
    assert float(B.price(**at, median=True)) == pytest.approx(0.5)
    assert float(B.price(**at)) == pytest.approx(0.5 - 0.5 * 0.6 * math.sqrt(7 / 365) * 0.3989, abs=2e-3) and float(B.price(**at)) < 0.5

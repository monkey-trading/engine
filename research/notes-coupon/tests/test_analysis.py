"""This module tests the daily results that are read from a run, and the coupon grid on a house with flat income."""

import numpy as np
import pytest

from coupon import analysis


def run_of(nav, min_nav, capital=100.0):
    return {"capitals": np.array([capital]), "daily_nav": np.array(nav, float)[:, None, :], "min_nav": np.array(min_nav, float)[:, None]}


def test_a_days_result_is_the_change_in_nav_and_the_first_is_from_the_capital():
    result, dip = analysis.daily_results(run_of([[110, 105, 130]], [[100]]))
    assert result[0, 0].tolist() == [10, -5, 25]
    assert dip[0, 0] == 0.0


def test_the_hourly_dip_is_how_far_below_the_daily_low_the_nav_went():
    _, dip = analysis.daily_results(run_of([[110, 95, 130]], [[80]]))
    assert dip[0, 0] == 15.0
    _, none = analysis.daily_results(run_of([[110, 105, 130]], [[104]]))  # The daily low includes the capital, which is 100.
    assert none[0, 0] == 0.0


def test_a_house_earning_more_than_its_coupon_distributes_the_rest_and_never_falls_below_the_floor():
    daily = np.full((50, 90), 1000.0)
    grid = analysis.coupon_grid(daily, np.zeros(50), floor=1e6, claims=3e6, coupons=(0, 1000), years=20)
    assert grid[0]["coupon_paid_mean"] == 0 and grid[0]["held_days_share"] == 0
    paid = 3e6 * ((1 + 0.1 / 365) ** 360 - 1)  # This is 360 days of 10% on 3e6, compounding daily.
    assert grid[1000]["coupon_paid_mean"] == pytest.approx(paid)
    assert grid[1000]["stakers_mean"] == pytest.approx(0.8 * (360 * 1000.0 - paid))
    assert grid[1000]["stakers_cost"] == pytest.approx(0.8 * paid)
    assert grid[1000]["p_episode_7"] == 0.0 and grid[1000]["impaired_paths"] == 0.0


def test_a_house_earning_less_than_its_coupon_stays_below_the_floor_and_the_notes_are_whole():
    daily = np.full((50, 90), 1000.0)
    grid = analysis.coupon_grid(daily, np.zeros(50), floor=1e6, claims=3e6, coupons=(1500,), years=20)
    row = grid[1500]  # A coupon of 15% on 3e6 accrues 1,233 a day, against 1,000 of income.
    assert row["p_episode_28"] == 1.0 and row["episode_max_days"] == 360
    assert row["stakers_mean"] == 0.0 and row["impaired_paths"] == 0.0
    assert row["p_episode_28_over_none"] == 1.0

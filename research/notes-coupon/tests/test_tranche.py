"""This module tests the tranche's recursion on hand-worked cases."""

import numpy as np
import pytest

from coupon import tranche
from coupon.tranche import Tranche

FLOOR = 100.0


def run(result, claims=300.0, rate=1000.0, dip=None):
    return tranche.run(Tranche(FLOOR, claims, rate), np.array([result], dtype=float), dip)


def test_no_coupon_and_no_income_leaves_the_junior_equity_at_the_floor():
    out = run([0.0] * 10, rate=0.0)
    assert out["paid"][0] == 0 and out["episode"][0] == 0 and out["depth"][0] == 0
    assert out["held"][0] == 0  # The junior equity is at the floor and not below it.


def test_income_above_the_coupon_is_distributed_and_the_coupon_is_not():
    # A coupon of 10% a year on claims of 300 accrues 300 * 0.1 / 365 on day one. The rest of the income of 1.0 is paid out.
    out = run([1.0])
    accrued = 300 * 0.1 / 365
    assert out["coupon"][0] == pytest.approx(accrued)
    assert out["paid"][0] == pytest.approx(1.0 - accrued)
    assert out["episode"][0] == 0


def test_a_day_that_earns_less_than_its_coupon_ends_below_the_floor_until_income_closes_the_gap():
    accrued = 300 * 0.1 / 365
    out = run([0.0, 0.0, 5.0])
    assert out["episode"][0] == 2  # There are two days below the floor, and the third day closes the gap.
    assert out["depth"][0] > 0
    gap = 300 * ((1 + 0.1 / 365) ** 2 - 1)  # This is the coupon of the two days.
    third = 300 * (1 + 0.1 / 365) ** 2 * 0.1 / 365
    assert out["paid"][0] == pytest.approx(5.0 - gap - third)
    assert accrued > 0


def test_a_loss_inside_the_junior_equity_leaves_the_notes_whole():
    out = run([-60.0], rate=0.0)
    assert out["impaired"][0] == 0.0
    assert out["depth"][0] == pytest.approx(0.6)


def test_a_loss_past_the_junior_equity_falls_on_the_notes_in_proportion_to_their_claims():
    # The junior equity is 100 and the loss is 130, so the notes lose 30 of their claims of 300.
    out = run([-130.0], rate=0.0)
    assert out["impaired"][0] == pytest.approx(30 / 300)


def test_the_hourly_dip_deepens_the_impairment():
    out = run([-90.0], rate=0.0, dip=np.array([40.0]))
    assert out["impaired"][0] == pytest.approx(30 / 300)


def test_the_notes_recover_with_the_house_but_the_deepest_point_stands():
    out = run([-130.0, 200.0], rate=0.0)
    assert out["impaired"][0] == pytest.approx(30 / 300)
    assert out["paid"][0] == pytest.approx(70.0)  # This is 200, less the 30 by which the junior equity was under water and the 100 that it keeps.


def test_chain_takes_each_years_segments_from_the_paths_it_names():
    daily = np.arange(6, dtype=float).reshape(3, 2)
    dip = np.array([1.0, 5.0, 2.0])
    result, deepest = tranche.chain(daily, dip, np.array([[0, 2], [1, 1]]))
    assert result.tolist() == [[0, 1, 4, 5], [2, 3, 2, 3]]
    assert deepest.tolist() == [2.0, 5.0]


def test_quiet_stretch_recovery_is_the_coupon_owed_over_the_net_income():
    out = tranche.quiet_recovery(1000.0, 3.0e6, 90, 10_000.0)
    owed = 3.0e6 * ((1 + 0.1 / 365) ** 90 - 1)
    assert out["shortfall"] == pytest.approx(owed)
    assert out["recovery_days"] == pytest.approx(owed / (10_000.0 - out["claims"] * 0.1 / 365))
    assert tranche.quiet_recovery(1000.0, 3.0e6, 90, 100.0)["recovery_days"] == float("inf")


def test_a_held_back_day_is_a_day_that_ends_below_the_floor():
    out = run([0.0, 0.0, 5.0])
    assert out["held"][0] == 2

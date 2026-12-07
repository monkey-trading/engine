"""The discount report's helpers on hand cases."""

import pytest

from caps import discount


def test_the_discount_a_budget_allows_is_where_the_loss_first_reaches_it():
    pts = [(0, 10e6), (10, 20e6), (20, 30e6)]
    assert discount.carried(pts, 15e6) == pytest.approx(5.0)
    assert discount.carried(pts, 25e6) == pytest.approx(15.0)
    assert discount.carried(pts, 40e6) is None  # the loss stays within it across every point run
    assert discount.carried(pts, 5e6) == 0.0  # already over it with no discount


def test_a_flat_stretch_does_not_move_where_a_budget_is_first_reached():
    pts = [(0, 10e6), (5, 18e6), (10, 18e6), (15, 20e6)]
    assert discount.carried(pts, 19e6) == pytest.approx(12.5)
    assert discount.carried(pts, 12e6) == pytest.approx(5 * 2 / 8)


def test_the_worst_market_is_the_one_that_refuses_most():
    assert discount.worst({"refused_by_market": '{"BTC-USD": 0.004, "ETH-USD": 0.002}'}) == ("BTC-USD", 0.004)


def test_a_loss_already_over_budget_with_no_discount_carries_none_and_a_run_without_points_carries_nothing():
    assert discount.carried([(0, 25e6), (5, 15e6), (10, 30e6)], 20e6) == 0.0
    assert discount.carried([], 20e6) is None


def test_the_report_labels_each_tier_with_the_discount_it_ran(tmp_path):
    (tmp_path / "discounts.json").write_text('{"0": 0.0, "1": 0.15, "2": 0.2, "3": 0.3}')
    try:
        discount.write(tmp_path)
        assert discount.DISCOUNTS[1] == 0.15
    finally:
        discount.DISCOUNTS[1] = 0.10

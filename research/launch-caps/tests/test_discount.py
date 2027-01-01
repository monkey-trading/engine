"""This module tests the helpers of the discount report on hand-worked cases."""

import json

import pytest

from caps import discount


def test_the_discount_a_budget_allows_is_where_the_loss_first_reaches_it():
    pts = [(0, 10e6), (10, 20e6), (20, 30e6)]
    assert discount.carried(pts, 15e6, 20) == pytest.approx(5.0)
    assert discount.carried(pts, 25e6, 20) == pytest.approx(15.0)
    assert discount.carried(pts, 40e6, 20) == float("inf")  # The loss stays within the budget across every run.
    assert discount.carried(pts, 5e6, 20) == 0.0  # The loss is already over the budget with no discount.


def test_a_curve_missing_its_baseline_or_a_run_is_not_measured():
    curve = (0, 10, 20)
    assert discount.carried([(10, 10e6), (20, 30e6)], 20e6, 20, curve) is None  # There is no run at a discount of zero.
    assert discount.carried([(0, 10e6), (20, 30e6)], 20e6, 20, curve) is None  # The run at 10% is missing.
    assert discount.carried([(0, 10e6), (10, 20e6), (20, 30e6)], 25e6, 20, curve) == pytest.approx(15.0)


def test_the_runs_either_side_of_a_budget_are_named():
    pts = [(0, 10e6), (5, 18e6), (10, 22e6)]
    assert discount.bracket(pts, 20e6) == "5% within, 10% over"
    assert discount.bracket(pts, 30e6) == "10% within"
    assert discount.bracket(pts, 5e6) == "0% over"


def test_a_curve_that_does_not_reach_the_full_discount_or_has_no_points_is_not_measured():
    assert discount.carried([], 20e6, 30) is None
    assert discount.carried([(0, 10e6)], 20e6, 30) is None
    assert discount.carried([(0, 10e6), (10, 15e6)], 20e6, 30) is None  # The loss is within the budget, but the runs reach only 10%.


def test_a_flat_stretch_does_not_move_where_a_budget_is_first_reached():
    pts = [(0, 10e6), (5, 18e6), (10, 18e6), (15, 20e6)]
    assert discount.carried(pts, 19e6, 15) == pytest.approx(12.5)
    assert discount.carried(pts, 12e6, 15) == pytest.approx(5 * 2 / 8)


def test_a_loss_already_over_budget_with_no_discount_carries_none():
    assert discount.carried([(0, 25e6), (5, 15e6), (10, 30e6)], 20e6, 10) == 0.0


def test_the_worst_market_is_the_one_that_refuses_most():
    assert discount.worst({"refused_by_market": '{"BTC-USD": 0.004, "ETH-USD": 0.002}'}) == ("BTC-USD", 0.004)


def test_a_discount_names_its_results_exactly():
    assert [discount.pct_tag(x) for x in (0.0, 0.05, 0.1, 0.15, 0.3, 0.101, 0.104)] == ["0", "5", "10", "15", "30", "10.1", "10.4"]


def test_a_report_with_no_discounts_file_is_refused(tmp_path):
    with pytest.raises(SystemExit):
        discount.saved_discounts(tmp_path)


def test_the_report_states_and_looks_up_the_discounts_its_run_set(tmp_path, monkeypatch):
    results, trigger = tmp_path / "launch", tmp_path / "trigger"
    for d, income in (("0", 1.0), ("12.5", 2.0), ("20", 3.0), ("30", 4.0)):
        out = trigger / f"discount_{d}"
        out.mkdir(parents=True)
        (out / "recommended.json").write_text(json.dumps({"flows": {f: {discount.TRIGGER: {"fire_share": 0.01, "raised_share": 0.0, "episodes_a_year": 1.0,
                                                                                         "daily_room_mean": 1e6, "daily_room_p95": 2e6,
                                                                                         "stress": {"pre_opened": {"house_loss": 1e6}, "per_spell": {"house_loss": 0.0}}},
                                                                    discount.ALTERNATIVE: {"fire_share": 0.01, "raised_share": 0.0, "episodes_a_year": 1.0,
                                                                                           "daily_room_mean": 1e6, "daily_room_p95": 2e6,
                                                                                           "stress": {"pre_opened": {"house_loss": 1e6}, "per_spell": {"house_loss": 0.0}}}}
                                                       for f in ("current", "target")}}))
        for flow in ("current", "target"):
            (out / f"honest_{flow}.json").write_text(json.dumps({"house": {"income_per_day": income * 1e6}}))
            (out / f"stress_{flow}.json").write_text(json.dumps({"untriggered": {"pre-opened, from the last repricing": {"house_loss": 2e6}}}))
    results.mkdir()
    (results / "discounts.json").write_text('{"0": 0.0, "1": 0.125, "2": 0.2, "3": 0.3}')
    row = {"spread_income_mean": 1e6, "fee_mean": 1e6, "distributed_mean": 9e7, "refused_share_directional": 0.0, "bad_debt_mean": 0.0}
    (results / "income.json").write_text(json.dumps({"tier 1, current": {"retained_nav": 107e6, "row": row}}))
    monkeypatch.setattr(discount, "LOSS_RATE", trigger)
    text = discount.write(results)
    assert "Tiers 1 to 3 take 12.5%, 20% and 30% off" in text and "10%, 20%" not in text
    assert "| 1 (12.5%) | current | $107M |" in text and "(13%)" not in text and "(10%)" not in text  # The labels state the discounts exactly.
    assert "| 12.5% | current | $2M |" in text  # The trigger tables are by discount, and this row reads the income in the directory `discount_12.5`.

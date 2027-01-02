"""This module tests the coupon rule on scenarios that the tests make up."""

from coupon import propose


def scenario(stakers: dict, rises: dict | None = None, impaired: dict | None = None):
    grid = {}
    for c, v in stakers.items():
        grid[str(c)] = {"stakers_mean": v, "p_episode_14_over_none": (rises or {}).get(c, 0.0), "impaired_paths": (impaired or {}).get(c, 0.0)}
    return {"coverage": {"3": grid}}


def test_the_coupon_is_the_largest_that_leaves_stakers_ninety_percent_in_every_scenario():
    runs = {"a": scenario({0: 100, 500: 95, 1000: 90, 1500: 85}), "b": scenario({0: 100, 500: 92, 1000: 80, 1500: 70})}
    out = propose.coupon(runs, [0, 500, 1000, 1500])
    assert out["coupon_bps"] == 500
    assert out["verdicts"][1000]["binding"] == "b"


def test_a_rise_in_long_below_floor_runs_or_any_impairment_disallows_a_coupon():
    runs = {"a": scenario({0: 100, 500: 99, 1000: 98}, rises={1000: 0.06})}
    assert propose.coupon(runs, [0, 500, 1000])["coupon_bps"] == 500
    runs = {"a": scenario({0: 100, 500: 99, 1000: 98}, impaired={500: 0.001})}
    assert propose.coupon(runs, [0, 500, 1000])["coupon_bps"] == 0


def test_no_stakers_distributions_leave_the_coupon_unconstrained_by_them():
    runs = {"a": scenario({0: 0, 500: 0})}
    assert propose.coupon(runs, [0, 500])["coupon_bps"] == 500

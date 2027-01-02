"""This module tests the farming cost and the boosts that it admits, on hand-worked cases and on the launch genesis."""

import math
import tomllib

import pytest

from coupon import boost
from coupon.common import REPO


def test_a_tier_costs_its_volume_each_thirty_days_at_the_farming_rate():
    # A volume of $25M at 0.5 basis points costs $1,250 a window, and there are 365 / 30 windows a year.
    assert boost.annual_cost(25e6, 0.5) == pytest.approx(25e6 * 0.5e-4 * 365 / 30)


def test_the_boost_is_the_most_whose_extra_coupon_the_farming_cost_covers():
    # A volume of $250M at 0.5 basis points costs $152,083 a year. On a principal of $10M at 8%, the boost adds principal * 0.08 * b, so b is 19.0%.
    b = boost.max_boost_bps(250e6, 0.5, 10e6, 800.0)
    assert b == 1901
    assert 10e6 * 0.08 * b / 1e4 <= boost.annual_cost(250e6, 0.5) < 10e6 * 0.08 * (b + 1) / 1e4


def test_the_boost_falls_with_the_principal_and_the_coupon():
    small = boost.max_boost_bps(25e6, 0.5, 1e6, 800.0)
    assert small > boost.max_boost_bps(25e6, 0.5, 2e6, 800.0) > boost.max_boost_bps(25e6, 0.5, 4e6, 800.0)
    assert boost.max_boost_bps(25e6, 0.5, 1e6, 400.0) > small
    assert boost.max_boost_bps(25e6, 0.5, 0.0, 800.0) == 0 and boost.max_boost_bps(25e6, 0.5, 1e6, 0.0) == 0


def test_the_table_never_falls_with_the_tier_and_is_capped():
    volumes = [0.0, 1e6, 25e6, 250e6]
    t = boost.table(volumes, 0.5, 5e6, 800.0, cap_bps=10_000)
    assert t[0] == 0 and t == sorted(t)
    assert boost.table(volumes, 0.5, 1.0, 800.0, cap_bps=10_000)[-1] == 10_000


def test_the_break_even_principal_inverts_the_boost():
    p = boost.breakeven_principal(250e6, 0.5, 800.0, 1901.0)
    assert 1901 == boost.max_boost_bps(250e6, 0.5, p, 800.0) or 1900 == boost.max_boost_bps(250e6, 0.5, p, 800.0)
    assert boost.breakeven_principal(250e6, 0.5, 800.0, 0.0) == math.inf


def test_the_hold_curve_charges_less_the_longer_a_position_is_held():
    assert boost.fee_at_hold(60.0) > boost.fee_at_hold(900.0) >= 0.10 - 1e-9


def test_farming_a_market_costs_at_least_its_first_band_and_the_cheapest_is_fx():
    with (REPO / "config" / "production-genesis.toml").open("rb") as fh:
        genesis = tomllib.load(fh)["genesis"]
    rows = boost.farming_costs(genesis)
    assert len(rows) == len(genesis["markets"])
    assert all(r["farming_bps"] >= r["first_band_bps"] for r in rows)
    assert rows[0]["symbol"] in ("EUR-USD", "GBP-USD") and rows[0]["first_band_bps"] == 0.4

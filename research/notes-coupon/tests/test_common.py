"""This module tests the deployment's floor, the engine's limits and the production caps as this study reads them."""

import tomllib
from types import SimpleNamespace

import numpy as np

from coupon import common, sim


def test_the_floor_is_the_deployments():
    assert common.liquidity_floor() == 30_500_000.0


def test_the_bounds_are_the_engines():
    b = common.bounds()
    assert b["coupon_bps"] == (0, 2000) and b["boost_bps"] == (0, 10_000) and b["coverage_bps"] == (0, 50_000)
    assert b["redemption_notice_days"] == (7, 90) and b["max_cut_notice_days"] == 180


def test_the_production_caps_are_each_markets_floor_in_the_runs_order():
    with (common.REPO / "config" / "production-genesis.toml").open("rb") as fh:
        genesis = tomllib.load(fh)["genesis"]
    markets = SimpleNamespace(symbols=["ETH-USD", "BTC-USD"])
    floors, total = sim.production_caps(markets, genesis)
    assert np.allclose(floors, [17_800_000.0, 31_600_000.0]) and total == 61_000_000.0

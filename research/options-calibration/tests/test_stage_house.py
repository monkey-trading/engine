"""These tests check the caps and the spread that the `house` stage derives from a simulation.
"""

import numpy as np
import pytest

from opts import stage_house as S


def sim(n=4000, seed=0):
    rng = np.random.default_rng(seed)
    return {"delta": rng.normal(0, 1, n), "gamma": rng.normal(-1, 0.5, n), "vega": rng.normal(-1, 0.5, n),
            "gross_vega": rng.uniform(2, 4, n), "pnl": rng.normal(0.1, 1, n), "z_spot": 0.05, "z_vol": 10.0,
            "beta": {}, "windows": 1}


def test_loss_at_the_caps_meets_the_budget_at_the_quantile():
    s = sim()
    c = S.caps_from(s, budget=0.05, quantile=0.999)
    assert c["loss_q"]["q99.9"] == pytest.approx(0.05)
    assert sum(c["binding"].values()) == pytest.approx(1.0)


def test_caps_scale_linearly_with_the_budget():
    s = sim()
    a, b = S.caps_from(s, budget=0.025), S.caps_from(s, budget=0.05)
    for k in ("delta_share", "gamma_share", "vega_share"):
        assert b[k] == pytest.approx(2 * a[k])
    # The spread per vol point is independent of the budget.
    assert b["spread_pts"] == a["spread_pts"]


def test_caps_keep_the_equal_loss_proportions():
    c = S.caps_from(sim())
    assert c["delta_share"] / c["vega_share"] == pytest.approx((1 / 0.05) / (1 / 10.0))
    assert c["spread_pts"]["q99"] <= c["spread_pts"]["q99.9"]


def test_spread_is_the_loss_quantile_over_the_vega_traded():
    s = sim()
    c = S.caps_from(s, budget=0.05, quantile=0.999)
    d0, g0, v0 = S.H.size_caps(s["z_spot"], s["z_vol"])
    scale = np.minimum.reduce([d0 / np.abs(s["delta"]), g0 / np.abs(s["gamma"]), v0 / np.abs(s["vega"])])
    expected = c["loss_q"]["q99"] / float(np.mean(c["lambda"] * scale * s["gross_vega"]))
    assert c["spread_pts"]["q99"] == pytest.approx(expected, rel=1e-6)

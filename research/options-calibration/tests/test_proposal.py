"""These tests check how `opts.proposal` rounds the studies' figures into the options proposal, and how it formats the
proposal.
"""

import pytest

from opts import proposal as P


def inputs(spread=3.85, drift=None):
    bounds = {"level": {"weekly": {"q0": 22.08, "q100": 145.09}, "monthly": {"q0": 29.26, "q100": 143.57},
                        "dvol_hourly": {"q0": 31.47, "q100": 166.39}},
              "step_per_minute_weekly_q99.99": 1.576, "step_per_hour_weekly_q99.9": 19.707,
              "staleness_drift": drift or {"1": 0.8, "2": 1.5, "5": 2.9, "10": 4.4, "15": 5.3, "30": 7.1, "60": 10.4}}
    house = {"delta_share": 0.274343, "gamma_share": 0.036264999, "vega_share": 0.000858999,
             "spread_by_horizon_h": {"1": {"q99": spread}}}
    return {"BTC": bounds, "ETH": bounds}, {"BTC": house, "ETH": house}


def test_units():
    assert P.bps(1.75) == 175 and P.bps(20) == 2000
    # A cap rounds down.
    assert P.tenth_bps(0.036264999) == 3626 and P.tenth_bps(0.0362699) == 3626
    assert P.tenth_bps(0.2743439) == 27434


def test_bounds_round_outward_and_caps_inward():
    v = P.pick(*inputs())["BTC"]
    # The floor is 22.08 rounded down to a multiple of 5. The ceiling is 1.1 times 166.39 rounded up to a multiple of
    # 25.
    assert v["level_floor_pts"] == 20.0 and v["level_ceiling_pts"] == 200.0
    assert v["step_minute_pts"] == 1.75 and v["step_hour_pts"] == 20.0
    assert v["spread_pts"] == 4.0
    assert (v["delta_tenth_bps"], v["gamma_tenth_bps"], v["vega_tenth_bps"]) == (27434, 3626, 85)


def test_staleness_is_the_longest_age_whose_drift_the_rounded_spread_covers():
    # The drift is 2.9 at 5 minutes and 4.4 at 10 minutes, against a spread of 4.0.
    assert P.pick(*inputs(spread=3.85))["BTC"]["staleness_ms"] == 5 * 60_000
    # A spread of 4.2 rounds up to 4.5.
    assert P.pick(*inputs(spread=4.2))["BTC"]["staleness_ms"] == 10 * 60_000
    # No age is covered, so the shortest age applies.
    assert P.pick(*inputs(spread=0.2))["BTC"]["staleness_ms"] == 60_000


def test_toml_names_each_underlying_and_the_window():
    text = P.toml({"BTC": P.pick(*inputs())["BTC"]})
    assert 'symbol = "BTC-USD"' in text and "settlement_window_ms = 1800000" in text
    assert "atm_vol_floor_bps = 2000" in text and "net_vega_cap_tenth_bps = 85" in text

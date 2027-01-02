"""These tests check the `binrules` stage on small tables of their own.

They check what the stage picks from the tables and what it writes.
"""

import csv
import json

import pytest

import numpy as np

from opts import binproposal as P
from opts import quote as Q
from opts import stage_binrules as SR
from opts import stage_bounds as SB

KINDS = ("hourly", "daily", "weekly")


def write(path, rows):
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)


@pytest.fixture
def tables(tmp_path, monkeypatch):
    for mod in (SR, SB):
        monkeypatch.setattr(mod, "RESULTS", tmp_path)
    short = {c: {"ratios": {"hourly": 0.6, "daily": 0.9, "weekly": 0.75}, "hour_profile": [0.8] * 12 + [1.2] * 12} for c in ("BTC", "ETH")}
    n = 24 * 800
    ts = 3_600_000 * np.arange(n, dtype=np.int64)
    # The values run from 36 to 60.
    close = 36.0 + 24.0 * (np.arange(n) % 10) / 9.0
    monkeypatch.setattr(Q.io, "dvol", lambda cur, resolution: (ts, close, close))
    ladder = {c: {"spot": 10_000.0, "dvol": {"q10": 35.0, "q50": 45.0, "q90": 60.0},
                  "kinds": {"hourly": {"sd_bps_median": 28.0}, "daily": {"sd_bps_median": 150.0}, "weekly": {"sd_bps_median": 430.0}}} for c in ("BTC", "ETH")}
    # The steps are in dollars, so they are 10, 80 and 200 basis points of 10,000.
    steps = {"hourly": 10.0, "daily": 80.0, "weekly": 200.0}
    write(tmp_path / "ladder.csv", [{"currency": c, "kind": k, "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "step_usd": steps[k], "sd_bps": 20.0}
                                    for c in ("BTC", "ETH") for k in KINDS])
    (tmp_path / "short.json").write_text(json.dumps(short))
    (tmp_path / "ladder.json").write_text(json.dumps(ladder))
    flips = [{"currency": c, "kind": k, "window_min": w, "expiries": 100, "flip_mean": 0.002 * w}
             for c in ("BTC", "ETH") for k in KINDS for w in (1, 2, 5, 10, 15, 30)]
    write(tmp_path / "window_flip.csv", flips)
    tails = [{"currency": c, "horizon": h, "k": k, "up": 0.30 / (1 + k), "down": 0.30 / (1 + k), "normal_one_side": 0.30 / (1 + k)}
             for c in ("BTC", "ETH") for h in KINDS for k in (0.5, 1.0, 2.0)]
    write(tmp_path / "jump_tails.csv", tails)

    # The stub prices a push of both venues at 20 dollars per basis point of the shift. It prices a push of one venue at
    # 200 dollars per basis point of the shift. It gives no one-venue price when twice the shift is over the divergence
    # limit.
    def push(cur, shift_bps, divergence_bps):
        if 2.0 * shift_bps > divergence_bps:
            return {"one_venue": None, "both_venues": 20.0 * shift_bps, "cheapest": 20.0 * shift_bps}
        one = 20.0 * shift_bps * 10.0
        return {"one_venue": one, "both_venues": 20.0 * shift_bps, "cheapest": min(one, 20.0 * shift_bps)}

    monkeypatch.setattr(SR, "push_costs", push)
    return tmp_path


def test_rules_pick_the_documented_windows_and_a_cutoff_no_shorter_than_them(tables):
    out = SR.run()
    for cur in ("BTC", "ETH"):
        k = out[cur]["kinds"]
        assert k["daily"]["window_min"] == k["weekly"]["window_min"] == 30
        assert 1 <= k["hourly"]["window_min"] <= 10
        for kind in KINDS:
            assert k[kind]["cutoff_min"] >= k[kind]["window_min"]
            assert k[kind]["alpha"] == SR.ALPHA and k[kind]["half_width_sd"] == SR.HALF_WIDTH_SD
        assert out[cur]["option_series_flip"] == pytest.approx(0.002 * 30)


def test_a_bad_quote_never_moves_the_hourly_average_by_more_than_a_quarter_rung(tables):
    k = SR.run()["BTC"]["kinds"]["hourly"]
    # The rounded step at the 10th percentile level is 10 basis points of the index.
    assert k["spacing_bps"] == pytest.approx(10.0)
    assert k["bad_quote_shift_bps"] <= 0.25 * k["spacing_bps"] + 1e-9
    # The push is a quarter of the band's tightest rung.
    assert k["ceiling_spacing_bps"] <= k["spacing_bps"] and k["shift_bps"] == pytest.approx(0.25 * k["ceiling_spacing_bps"])


def test_the_payout_ceiling_is_the_cheapest_push_times_the_window_in_minutes(tables):
    k = SR.run()["BTC"]["kinds"]["daily"]
    cost = k["attack_cost_usd"]
    # A daily rung's push is past the limit for one venue.
    assert cost["one_venue"] is None and cost["cheapest"] == pytest.approx(cost["both_venues"])
    assert k["payout_ceiling_usdc"] == P.payout_ceiling(cost["cheapest"], k["window_min"])
    assert k["payout_ceiling_one_sweep_usdc"] == P.payout_ceiling(cost["cheapest"])


def test_the_stage_writes_its_tables(tables):
    SR.run()
    rows = list(csv.DictReader((tables / "binary_rules.csv").open()))
    assert len(rows) == 6 and {r["kind"] for r in rows} == set(KINDS)
    cut = list(csv.DictReader((tables / "binary_cutoff.csv").open()))
    assert {int(r["cutoff_min"]) for r in cut} == set(SR.CUTOFF_GRID_MIN)
    assert all(float(r["lag_spread_at_the_money"]) > 0 for r in cut)
    assert {r["level"] for r in cut} == {"q10", "q50", "q90"}
    by = {}
    for r in cut:
        if r["currency"] == "BTC" and r["kind"] == "hourly" and r["cutoff_min"] == "15":
            by[r["level"]] = float(r["lag_spread_at_the_money"])
    # A quieter level makes a binary more sensitive to a basis point.
    assert by["q10"] > by["q50"] > by["q90"]
    trade = list(csv.DictReader((tables / "binary_window_tradeoff.csv").open()))
    assert all(float(r["variance_kept"]) <= 1 for r in trade)
    reach = list(csv.DictReader((tables / "binary_reach.csv").open()))
    by = {float(r["reach_of_a_rung"]): float(r["cheapest_push_usd"]) for r in reach if r["currency"] == "BTC" and r["kind"] == "hourly"}
    # A push that reaches further costs more.
    assert by[0.5] > by[0.25] > by[0.125] > by[0.0625]


def test_the_ceilings_are_priced_at_the_rung_of_the_bands_top_when_it_lies_above_the_index(tables):
    # The fixture's index is 10,000. Its round step gives a band that reaches above the index, unlike the ladder of the
    # `tables` fixture, whose bands end at it.
    spot = 10_000.0
    sd = {"hourly": 28.0, "daily": 150.0, "weekly": 430.0}
    steps = {"hourly": 10.0, "daily": 100.0, "weekly": 200.0}
    write(tables / "ladder.csv", [{"currency": c, "kind": k, "vol_regime": "q10", "alpha": 0.5, "half_width_sd": 2.5, "step_usd": steps[k], "sd_bps": sd[k]}
                                  for c in ("BTC", "ETH") for k in KINDS])
    # The loop leaves out the hourly kind, whose band's top is the index itself.
    for kind in ("daily", "weekly"):
        k = SR.run()["BTC"]["kinds"][kind]
        # The band's top lies above the reference price.
        assert k["spot_band_high_usd"] > spot
        spacing = steps[kind] / spot * 1e4
        assert k["spacing_bps"] == pytest.approx(spacing)
        assert k["ceiling_spacing_bps"] == pytest.approx(spacing * spot / k["spot_band_high_usd"]) and k["ceiling_spacing_bps"] < spacing
        # The push is a quarter of a rung, at the tightest rung that the band allows.
        assert k["shift_bps"] == pytest.approx(P.REACH * k["ceiling_spacing_bps"])
        # The push cost is read at that shift.
        assert k["attack_cost_usd"]["cheapest"] == pytest.approx(20.0 * k["shift_bps"])


def test_a_weeks_listing_pairs_are_the_distinct_weekly_and_daily_steps_over_its_levels():
    sds = {"daily": [0.01256 * f for f in (1.0, 1.03, 1.03)], "weekly": [0.03639 * f for f in (1.0, 1.03, 1.03)]}
    assert SR.step_pairs(sds, 35_000.0) == [(500.0, 250.0), (600.0, 200.0)]

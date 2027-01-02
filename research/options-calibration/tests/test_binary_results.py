"""These tests check that the committed binary results hold together, and that the proposal is what the stages'
figures give.

A test is skipped when `run.py binproposal` has not written the results.
"""

import csv
import json
import tomllib
from pathlib import Path

import pytest

from opts import binproposal as P

HERE = Path(__file__).resolve().parent.parent
RES = HERE / "results"
needs = pytest.mark.skipif(not (RES / "binary_proposal.json").exists(), reason="results are written by `run.py binproposal`")


def table():
    doc = tomllib.loads((RES / "binary_proposal.toml").read_text())["genesis"]["params"]["binaries"]
    prop = json.loads((RES / "binary_proposal.json").read_text())
    return doc, prop


@needs
def test_toml_matches_json():
    doc, prop = table()
    assert doc["price_tick_bps"] == P.bps(prop["tick"])
    assert [u["symbol"] for u in doc["underlyings"]] == ["BTC-USD", "ETH-USD"]
    for u in doc["underlyings"]:
        v = prop["underlyings"][u["symbol"].split("-")[0]]
        assert u["atm_vol_floor_bps"] == P.bps(v["level_floor_pts"] / 100) < u["atm_vol_ceiling_bps"] == P.bps(v["level_ceiling_pts"] / 100)
        assert 0 < u["max_step_per_minute_bps"] < u["max_step_per_hour_bps"] < u["atm_vol_ceiling_bps"] - u["atm_vol_floor_bps"]
        assert len(u["hour_factor_bps"]) == 24 and 0 < u["staleness_ms"] <= 3_600_000
        ratios = [r for _, r in u["vol_ratio_by_life_bps"]]
        assert ratios == sorted(ratios) and 0 < ratios[0] < 10_000
        assert [e["kind"] for e in u["expiries"]] == list(P.LAUNCH_KINDS)


@needs
def test_each_expiry_is_ordered_and_inside_its_life():
    doc, _ = table()
    for u in doc["underlyings"]:
        for e in u["expiries"]:
            life = e["life_ms"]
            assert 0 < e["settlement_window_ms"] <= life / 6 or e["kind"] != "hourly"
            # The cut-off is at least the window, so no bet is taken once the average has begun.
            assert e["settlement_window_ms"] <= e["cutoff_ms"] < life
            assert 0 < e["base_spread_bps"] < 1000 and e["max_strike_payout_usdc"] and float(e["max_strike_payout_usdc"]) > 0
            assert 0 < e["max_expiry_payout_tenth_bps"] <= e["max_strike_payout_tenth_bps"] < 100_000
            assert e["rung_spacing_sd_bps"] < e["ladder_half_length_sd_bps"]


@needs
def test_tail_floors_fall_with_distance_and_start_inside_the_normal_tail():
    doc, _ = table()
    assert [t["life_ms"] for t in doc["underlyings"][0]["tail_floors"]] == [h[1] for h in P.LIFE_KNOTS_MS]
    assert [r[0] for r in doc["underlyings"][0]["vol_ratio_by_life_bps"]] == [h[1] for h in P.LIFE_KNOTS_MS]
    for u in doc["underlyings"]:
        for t in u["tail_floors"]:
            for side in ("up_bps", "down_bps"):
                ks = [k for k, _ in t[side]]
                fs = [f for _, f in t[side]]
                assert ks == sorted(ks) and ks[0] == 10_000
                assert fs == sorted(fs, reverse=True) and fs[-1] >= P.bps(P.TICK)


@needs
def test_hour_factors_have_a_root_mean_square_of_one_and_the_busy_hour_is_the_us_open():
    _, prop = table()
    for cur, u in prop["underlyings"].items():
        f = u["hour_factor"]
        assert (sum(x * x for x in f) / 24) ** 0.5 == pytest.approx(1.0, abs=1e-9)
        assert max(f) == f[14] and min(f) == f[4]


@needs
def test_history_met_the_level_bounds_never_and_the_steps_rarely():
    rows = list(csv.DictReader((RES / "binary_hits.csv").open()))
    assert len(rows) == 10
    for r in rows:
        if r["bound"].startswith("level"):
            assert int(r["hits"]) == 0
        else:
            assert float(r["share"]) < 0.002


@needs
def test_the_day_of_both_markets_stays_within_the_budget_under_every_flow_tried():
    house = json.loads((RES / "binary_house.json").read_text())
    assert house["joint"]["loss_q"]["q99.9"] <= house["budget"] + 1e-9
    for cur in ("BTC", "ETH"):
        # One market alone loses less than both together.
        assert house[cur]["loss_q_at_proposed_caps"]["q99.9"] <= house["joint"]["loss_q"]["q99.9"] + 1e-9
    for r in csv.DictReader((RES / "binary_flows.csv").open()):
        assert float(r["loss_q99.9"]) <= 0.05 + 1e-9, r["case"]


@needs
def test_the_per_strike_cap_is_the_chosen_multiple_of_the_per_expiry_one():
    _, prop = table()
    house = json.loads((RES / "binary_house.json").read_text())
    for cur, u in prop["underlyings"].items():
        ratio = house[cur]["ratio"]
        for e in u["expiries"].values():
            assert e["cap_strike_tenth_bps"] == pytest.approx(e["cap_expiry_tenth_bps"] / ratio, abs=2)

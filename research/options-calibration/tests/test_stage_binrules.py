"""The rules stage on small tables of its own: what it picks from them and what it writes."""

import csv
import json

import pytest

import numpy as np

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
    short = {c: {"ratios": {"hourly": 0.6, "daily": 0.7, "weekly": 0.75}, "ratios_by_hour": [0.6] * 24} for c in ("BTC", "ETH")}
    n = 24 * 800
    ts = 3_600_000 * np.arange(n, dtype=np.int64)
    close = 36.0 + 24.0 * (np.arange(n) % 10) / 9.0  # 36 to 60
    monkeypatch.setattr(Q.io, "dvol", lambda cur, resolution: (ts, close, close))
    ladder = {c: {"dvol": {"q10": 35.0, "q50": 45.0, "q90": 60.0},
                  "kinds": {"hourly": {"sd_bps_median": 28.0}, "daily": {"sd_bps_median": 150.0}, "weekly": {"sd_bps_median": 430.0}}} for c in ("BTC", "ETH")}
    (tmp_path / "short.json").write_text(json.dumps(short))
    (tmp_path / "ladder.json").write_text(json.dumps(ladder))
    flips = [{"currency": c, "kind": k, "window_min": w, "expiries": 100, "flip_mean": 0.002 * w}
             for c in ("BTC", "ETH") for k in KINDS for w in (1, 2, 5, 10, 15, 30)]
    write(tmp_path / "window_flip.csv", flips)
    tails = [{"currency": c, "horizon": h, "k": k, "up": 0.30 / (1 + k), "down": 0.30 / (1 + k), "normal_one_side": 0.30 / (1 + k)}
             for c in ("BTC", "ETH") for h in KINDS for k in (0.5, 1.0, 2.0)]
    write(tmp_path / "jump_tails.csv", tails)
    books = [{"currency": c, "venue": v, "depth_bps": d, "snapshots": 3, "notional_median": 1e6, "notional_min": 1e6, "sweep_cost_median": 10.0 * d,
              "sweep_cost_min": 10.0 * d} for c in ("BTC", "ETH") for v in ("coinbase", "kraken") for d in (2, 5, 10, 20, 50, 100)]
    write(tmp_path / "book_depth.csv", books)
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
    assert k["bad_quote_shift_bps"] <= 0.25 * k["spacing_bps"] + 1e-9
    assert k["shift_bps"] == pytest.approx(0.25 * k["spacing_bps"])


def test_the_payout_ceiling_is_the_cheapest_push_times_the_window_in_minutes(tables):
    k = SR.run()["BTC"]["kinds"]["daily"]
    cost = k["attack_cost_usd"]
    assert cost["cheapest"] == min(cost["one_venue"], cost["both_venues"])
    assert k["payout_ceiling_usdc"] == pytest.approx(int(cost["cheapest"] * k["window_min"] / 100) * 100)
    assert k["payout_ceiling_one_sweep_usdc"] == pytest.approx(int(cost["cheapest"] / 100) * 100)


def test_the_stage_writes_its_tables(tables):
    SR.run()
    rows = list(csv.DictReader((tables / "binary_rules.csv").open()))
    assert len(rows) == 6 and {r["kind"] for r in rows} == set(KINDS)
    cut = list(csv.DictReader((tables / "binary_cutoff.csv").open()))
    assert {int(r["cutoff_min"]) for r in cut} == set(SR.CUTOFF_GRID_MIN)
    assert all(0 < float(r["lag_spread_at_the_money"]) < 1 for r in cut)
    assert {r["level"] for r in cut} == {"q10", "q50", "q90"}
    by = {}
    for r in cut:
        if r["currency"] == "BTC" and r["kind"] == "hourly" and r["cutoff_min"] == "15":
            by[r["level"]] = float(r["lag_spread_at_the_money"])
    assert by["q10"] > by["q50"] > by["q90"]  # a quieter level makes a binary more sensitive to a basis point
    trade = list(csv.DictReader((tables / "binary_window_tradeoff.csv").open()))
    assert all(float(r["variance_kept"]) <= 1 for r in trade)

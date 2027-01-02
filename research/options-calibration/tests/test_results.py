"""These tests check that the committed results hold together.

The proposal is what the stages' figures give, and the vectors cover the proposal's limits. The caps are the budgeted
loss, and the spread falls with the window. History never hit the level limits and rarely hit the step limits. The
README quotes the proposal verbatim.
"""

import json
import tomllib
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent.parent
RES = HERE / "results"
needs = pytest.mark.skipif(not (RES / "proposal.json").exists(), reason="results are written by `run.py proposal`")


@needs
def test_toml_matches_json_and_orders_its_bounds():
    prop = json.loads((RES / "proposal.json").read_text())
    doc = tomllib.loads((RES / "proposal.toml").read_text())["genesis"]["params"]["options"]
    assert doc["settlement_window_ms"] == 30 * 60 * 1000
    assert [u["symbol"] for u in doc["underlyings"]] == ["BTC-USD", "ETH-USD"]
    for u in doc["underlyings"]:
        v = prop[u["symbol"].split("-")[0]]
        assert u["atm_vol_floor_bps"] == v["level_floor_pts"] * 100 < u["atm_vol_ceiling_bps"] == v["level_ceiling_pts"] * 100
        assert 0 < u["max_step_per_minute_bps"] < u["max_step_per_hour_bps"] < u["atm_vol_ceiling_bps"] - u["atm_vol_floor_bps"]
        assert 0 < u["staleness_ms"] <= 3_600_000 and u["vol_spread_bps"] > 0
        for cap in ("delta", "gamma", "vega"):
            # The cap is under 100% of NAV.
            assert 0 < u[f"net_{cap}_cap_tenth_bps"] < 100_000


@needs
def test_history_never_hit_the_level_bounds_and_rarely_the_steps():
    import csv

    rows = list(csv.DictReader((RES / "proposal_hits.csv").open()))
    assert len(rows) == 10
    for r in rows:
        if r["bound"].startswith("level"):
            assert int(r["hits"]) == 0
        elif r["bound"].startswith("step"):
            assert float(r["share"]) < 0.002


@needs
def test_caps_are_the_budgeted_loss_and_the_spread_falls_with_the_window():
    house = json.loads((RES / "house.json").read_text())
    for cur, h in house.items():
        assert h["loss_q"]["q99.9"] == pytest.approx(h["budget"])
        assert sum(h["binding"].values()) == pytest.approx(1.0)
        s = h["spread_by_horizon_h"]
        assert s["1"]["q99"] < s["4"]["q99"] < s["24"]["q99"]


@needs
def test_vector_domain_follows_the_proposal():
    prop = json.loads((RES / "proposal.json").read_text())
    dom = json.loads((HERE / "vectors" / "math_vectors.json").read_text())["domain"]
    assert dom["sigma_lo"] == min(v["level_floor_pts"] for v in prop.values()) / 100
    assert dom["sigma_hi"] == max(v["level_ceiling_pts"] for v in prop.values()) / 100


@needs
def test_proposal_is_what_the_committed_figures_give():
    from opts import proposal
    from opts.stage_bounds import read_csv

    bounds = json.loads((RES / "bounds.json").read_text())
    house = json.loads((RES / "house.json").read_text())
    drift = read_csv(RES / "staleness_drift.csv")
    for cur in bounds:
        bounds[cur]["staleness_drift"] = {str(int(r["age_min"])): r["weekly_q99.9"] for r in drift if r["currency"] == cur}
    assert proposal.pick(bounds, house) == json.loads((RES / "proposal.json").read_text())
    assert proposal.toml(proposal.pick(bounds, house)).rstrip("\n") == (RES / "proposal.toml").read_text().rstrip("\n")


@needs
def test_readme_quotes_the_proposal_verbatim():
    body = (RES / "proposal.toml").read_text().split("[genesis.params.options]", 1)[1]
    assert body.strip() in (HERE / "README.md").read_text()

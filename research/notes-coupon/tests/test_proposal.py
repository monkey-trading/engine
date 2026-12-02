"""The committed proposal against the engine's bounds and the README."""

import json
import tomllib

from coupon import common

PROPOSAL = common.RESULTS / "proposal.toml"


def proposed() -> dict:
    with PROPOSAL.open("rb") as fh:
        return tomllib.load(fh)["genesis"]["notes"]


def test_the_proposal_is_within_the_engines_bounds():
    p, b = proposed(), common.bounds()
    assert b["coupon_bps"][0] <= p["coupon_bps"] <= b["coupon_bps"][1]
    assert all(b["boost_bps"][0] <= x <= b["boost_bps"][1] for x in p["tier_boosts_bps"])
    assert p["tier_boosts_bps"] == sorted(p["tier_boosts_bps"])
    days = p["cut_notice_ms"] / common.DAY_MS
    assert days > 28 and days <= b["max_cut_notice_days"] and days == int(days)


def test_the_genesis_has_the_same_tiers_as_the_proposal_has_boosts():
    with (common.REPO / "config" / "production-genesis.toml").open("rb") as fh:
        tiers = tomllib.load(fh)["genesis"]["params"]["volume_tiers"]
    assert len(proposed()["tier_boosts_bps"]) == len(tiers)


def test_the_readme_states_the_proposal():
    p = proposed()
    text = (common.HERE / "README.md").read_text()
    boosts = ", ".join(str(x) for x in p["tier_boosts_bps"])
    assert f"coupon_bps = {p['coupon_bps']}" in text
    assert f"tier_boosts_bps = [{boosts}]" in text
    assert f"cut_notice_ms = {p['cut_notice_ms']}" in text


def test_the_proposal_follows_the_stages_results():
    results = json.loads((common.RESULTS / "proposal.json").read_text())
    p = proposed()
    assert (results["coupon_bps"], results["tier_boosts_bps"], results["cut_notice_ms"]) == (p["coupon_bps"], p["tier_boosts_bps"], p["cut_notice_ms"])
    assert all(r["allowed"] for c, r in results["verdicts"].items() if int(c) <= p["coupon_bps"])

"""This module tests the committed proposal against the engine's limits and the README."""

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


def results(name: str) -> dict:
    return json.loads((common.RESULTS / name).read_text())


def test_the_readmes_numbers_are_the_results():
    from coupon.report import money, pct

    text = (common.HERE / "README.md").read_text()
    tranche, boost, notice = results("tranche.json"), results("boost.json"), results("notice.json")
    coupon = proposed()["coupon_bps"]
    runs = tranche["runs"].values()
    worst = min(r["coverage"]["3"][str(coupon)]["stakers_mean"] / r["coverage"]["3"]["0"]["stakers_mean"] for r in runs)
    assert f"| **{coupon}** | **{pct(worst)}** |" in text
    paid = next(iter(runs))["coverage"]["3"][str(coupon)]["coupon_paid_mean"]
    assert f"The coupon paid is {money(paid)} in the first year" in text and f"{money(0.8 * paid)}," in text
    for tier, boost_bps in zip((1, 2, 3), proposed()["tier_boosts_bps"][1:]):
        assert f"{boost_bps:,}" in text and boost["tables"]["whole tranche"][str(coupon)][tier] == boost_bps
    assert money(boost["guards"]["whole tranche"]) in text
    cut = next(r for r in notice["cuts"] if r["cut_days"] == proposed()["cut_notice_ms"] / common.DAY_MS)
    assert pct(cut["zero_income_shortfall_share"]) in text and money(cut["zero_income_shortfall"]) in text


def test_the_redemption_notice_the_study_assumes_is_the_genesis():
    assert common.redemption_notice_days() == 28

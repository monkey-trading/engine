"""This module writes `results/report.md` and `results/proposal.toml` from the results of the stages.

The report presents the proposed coupon, tier boosts and cut notice, with the results that support them.

This module does not run any stage or choose a value. `coupon/propose.py` applies the proposal's rules, and `run.py` runs the
stages and calls `write` for the `report` stage."""

import json

from coupon import notice, propose
from coupon.common import redemption_notice_days

DAY_MS = 86_400_000  # The number of milliseconds in a day.
STRESS_LOSSES = (10e6, 30.5e6, 45e6, 61e6, 91.5e6, 122e6)  # The instantaneous losses to the house, in US dollars, that the report applies to the notes.


def proposal(tranche: dict, boost: dict) -> dict:
    """Returns the three proposed values under the genesis's names, with the verdicts on each coupon that the proposal checked."""
    chosen = propose.coupon(tranche["runs"], tranche["coupons"])
    c = chosen["coupon_bps"]
    cut_days = notice.cut_for_window(propose.WINDOW_DAYS, redemption_notice_days())
    return {"coupon_bps": c, "tier_boosts_bps": boost["tables"]["whole tranche"][str(c)], "cut_notice_ms": int(cut_days * DAY_MS),
            "cut_notice_days": cut_days, "verdicts": chosen["verdicts"]}


def toml(p: dict) -> str:
    boosts = ", ".join(str(b) for b in p["tier_boosts_bps"])
    return (f"# Proposed by research/notes-coupon for the owner's decision; not applied.\n"
            f"# The senior notes' coupon, tier boosts and cut notice, in the genesis's names.\n"
            f"[genesis.notes]\ncoupon_bps = {p['coupon_bps']}\ntier_boosts_bps = [{boosts}]\ncut_notice_ms = {p['cut_notice_ms']} # {p['cut_notice_days']:.0f} days\n")


def money(x: float) -> str:
    return f"${x / 1e6:,.1f}M" if abs(x) >= 1e5 else f"${x:,.0f}"


def pct(x: float, digits: int = 1) -> str:
    return f"{100 * x:.{digits}f}%"


def table(header: list[str], rows: list[list]) -> str:
    out = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows]
    return "\n".join(out) + "\n"


def label(name: str) -> str:
    return name.removeprefix("unswept_").replace("_", " ")


def coupon_tables(tranche: dict, coupon: int) -> str:
    runs = tranche["runs"]
    rows = []
    for name, r in runs.items():
        g = r["coverage"]["3"]
        none, at = g["0"], g[str(coupon)]
        rows.append([label(name), money(none["stakers_mean"]), pct(at["stakers_mean"] / none["stakers_mean"]), pct(none["held_days_share"]), pct(at["held_days_share"]),
                     pct(none["p_episode_7"], 2), pct(at["p_episode_7"], 2), pct(at["p_episode_14"], 2), at["episode_max_days"], pct(at["depth_max"]),
                     pct(at["impaired_paths"], 2)])
    out = f"### The tranche at k = 3 and a coupon of {coupon} bps\n\n" + table(
        ["Scenario", "Stakers a year, no coupon", "Stakers keep", "Held-back days, no coupon", "Held-back days", "Years with 7+ days below floor, no coupon",
         "7+ days", "14+ days", "Longest run, days", "Deepest shortfall", "Years that impair the notes"], rows)
    rows = []
    for c in tranche["coupons"]:
        worst = min(r["coverage"]["3"][str(c)]["stakers_mean"] / r["coverage"]["3"]["0"]["stakers_mean"] for r in runs.values())
        low = runs["unswept_t0_target_flow_x0.25"]["coverage"]["3"]
        rows.append([c, pct(worst), pct(low[str(c)]["held_days_share"]), pct(max(r["coverage"]["3"][str(c)]["p_episode_14"] for r in runs.values()), 2)])
    out += "\n### The coupon grid at k = 3\n\n" + table(["Coupon, bps", "Stakers keep, worst scenario", "Held-back days, a quarter of target flow, tier 0",
                                                          "Years with 14+ days below floor, worst scenario"], rows)
    return out


def income_table(income: dict) -> str:
    rows = []
    for name, r in income["runs"].items():
        if "lanes" not in r:
            continue
        base = r["lanes"][0]
        for lane in r["lanes"][1:]:
            rows.append([label(name.removeprefix("swept_")), f"k = {lane['claims'] / income['floor']:.0f}", money(base["distributed_year"]), pct(base["refused_share"], 2),
                         pct(lane["refused_share"], 2), pct(lane["marginal_return"])])
    return "### What the notes' capital adds to the house\n\n" + table(
        ["Scenario", "Coverage", "Distributed a year, no notes", "Flow refused, no notes", "Flow refused", "Marginal return a year on the notes"], rows)


def stress_table(floor: float) -> str:
    claims = 3 * floor
    rows = []
    for loss in STRESS_LOSSES:
        share = min(max(loss - floor, 0.0) / claims, 1.0)
        rows.append([money(loss), pct(share), pct(1 - share)])
    return "### What an instantaneous loss does to the notes (k = 3, junior equity at the floor)\n\n" + table(
        ["Loss to the house", "Loss to the notes", "A note's value"], rows)


def boost_tables(boost: dict, coupon: int) -> str:
    guards = boost["guards"]
    rows = [[g, money(p), *boost["tables"][g][str(coupon)]] for g, p in guards.items()]
    rows += [["whole tranche, coupon 2,000 bps", money(guards["whole tranche"]), *boost["tables"]["whole tranche"]["2000"]]]
    out = f"### The boost no holder of a given size profits from farming, at a coupon of {coupon} bps\n\n" + table(
        ["Largest holding guarded", "Principal", "Tier 0", "Tier 1", "Tier 2", "Tier 3"], rows)
    rows = [[f"{money(v)} a 30 days", money(a)] for v, a in zip(boost["volumes"][1:], boost["annual_cost"][1:])]
    out += "\n### What each tier costs to hold by farming\n\n" + table(["Tier's counted volume", "Cost a year"], rows)
    rows = [[b, *[money(x) if x < 1e12 else "never" for x in boost["owner_style"]["breakeven"][str(coupon)][1:]]] for b in [boost["owner_style"]["boosts"]]]
    out += "\n### The principal above which farming pays, for boosts of 1,000, 2,500 and 5,000 bps at tiers 1 to 3\n\n" + table(["Boosts", "Tier 1", "Tier 2", "Tier 3"], rows)
    rows = [[r["symbol"], r["first_band_bps"], f"{r['sigma_1s_bps']:.3f}", f"{r['farming_bps']:.3f}"] for r in boost["farming"][:6]]
    return out + "\n### The cheapest markets to farm\n\n" + table(["Market", "First band, bps", "One-second sigma, bps", "Farming cost, bps of counted volume"], rows)


def notice_tables(n: dict) -> str:
    rows = [[r["cut_days"], r["request_window_days"], r["stretch_days"], money(r["zero_income_shortfall"]), pct(r["zero_income_shortfall_share"])] for r in n["cuts"]]
    out = f"### The cut notice, redemption notice {n['redemption_days']} days, coupon {n['coupon_bps']} bps\n\n" + table(
        ["Cut notice, days", "Days to ask to redeem after the vote is logged", "Days a coupon runs on after stakers decide", "Shortfall if the house earns nothing meanwhile", "Share of floor"], rows)
    rows = [[q["quiet_days"], q["income"], q["day"], money(q["daily_income"]), money(q["shortfall"]), pct(q["shortfall_share"]),
             "never" if q["recovery_days"] == float("inf") else f"{q['recovery_days']:.1f}"] for q in n["quiet"]]
    return out + "\n### A quiet stretch, then income again\n\n" + table(
        ["Quiet days", "Income afterwards", "Day", "Daily income", "Shortfall", "Share of floor", "Days to close it"], rows)


def balance_table(tranche: dict, coupon: int) -> str:
    rows = []
    for name, r in tranche["runs"].items():
        g = r["coverage"]["3"]
        none, at = g["0"], g[str(coupon)]
        rows.append([label(name), money(none["stakers_mean"]), money(at["coupon_paid_mean"]), money(at["stakers_mean"]),
                     f"{at['coupon_paid_mean'] / (at['stakers_mean'] + at['coupon_paid_mean']):.1%}"])
    return "### Notes and stakers at the same flow (k = 3, a year)\n\n" + table(
        ["Scenario", "Stakers' distributions, no coupon", "Coupon paid", "Stakers' distributions, with the coupon", "Coupon as a share of what stakers and notes receive"], rows)


def write(results, tranche: dict, income: dict, boost: dict, notice_result: dict) -> None:
    p = proposal(tranche, boost)
    (results / "proposal.json").write_text(json.dumps(p, indent=1) + "\n")
    (results / "proposal.toml").write_text(toml(p))
    c = p["coupon_bps"]
    text = "# Senior notes: coupon, tier boosts and cut notice\n\nEvery value here is proposed. See `README.md` for the method.\n\n```toml\n" + toml(p) + "```\n\n"
    text += "\n".join([coupon_tables(tranche, c), balance_table(tranche, c), income_table(income), stress_table(tranche["floor"]), boost_tables(boost, c), notice_tables(notice_result)])
    (results / "report.md").write_text(text)

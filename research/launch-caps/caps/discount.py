"""This module writes `results/discount/report.md`, the report on the discount design's tiers.

In the discount design, tier 0 trades at each market's own margin bands, and tiers 1 to 3 trade at a discount on those
bands. The report compares the tiers against the house cap floors, the retained NAV and the level 2 loss trigger. It
reads the results of the stages in this study and the results of the loss-rate trigger study (`research/loss-rate-trigger`).

This module does not run any stage. `run.py` runs them and calls `write` for the `discount_report` stage."""

import csv
import json
from pathlib import Path

from caps.common import RESEARCH
from caps.report import OPERATOR_SHARE, DAYS, pct, table, usd

TIERS = (0, 1, 2, 3)
LOSS_RATE = RESEARCH / "loss-rate-trigger" / "results"
TRIGGER = "a day, zero"  # The proposed trigger's name in the loss-rate trigger study's results: a window of a day and a threshold of zero.
ALTERNATIVE = "60 minutes, 22.5 bps of the total cap"  # The alternative trigger's name in those results.
GAP_MARKETS = ("EUR-USD", "US500", "US100", "JP225", "XAG-USD", "XAU-USD", "WTI")


def pct_tag(share: float) -> str:
    """Returns a discount in per cent as the name of its results directory spells it, rounded to six decimal places and formatted to at most six significant digits: `0.05` is `5`, and `0.101` is `10.1`."""
    return f"{round(100 * share, 6):g}"


def label(share: float) -> str:
    """Returns a discount as a table spells it, in per cent, with the same rounding as `pct_tag`."""
    return f"{pct_tag(share)}%"


def rows(path: Path) -> list[dict]:
    with path.open() as fh:
        return list(csv.DictReader(fh))


def row_of(path: Path, family: str, level: float = 0.0) -> dict | None:
    return next((r for r in rows(path) if r["family"] == family and float(r["level"]) == level), None)


def worst(row: dict) -> tuple[str, float]:
    refused = json.loads(row["refused_by_market"])
    market = max(refused, key=refused.get)
    return market, refused[market]


def floors_section(results: Path, flow: str, disc: dict) -> list[str]:
    name = "joint.csv" if flow == "current" else "joint_target.csv"
    body = []
    for t in TIERS:
        path = results / f"tier{t}" / name
        r = row_of(path, "genesis") if path.exists() else None
        if r is None:
            continue
        market, share = worst(r)
        body.append([t, label(disc[t]), usd(float(r["total_floor"])), pct(float(r["p_ever"])), pct(float(r["p_ever_upper"])), pct(float(r["p_short"])),
                     pct(float(r["refused_share_week1"]), 1), pct(float(r["refused_share_directional"])), f"{pct(share)} ({market})",
                     usd(float(r["min_nav_p01"])), usd(float(r["bad_debt_mean"])), usd(float(r["spread_income_mean"])), usd(float(r["nav_end_p50"]))])
    return table(["Tier", "Margin discount", "Market floors", "NAV below zero", "One-sided 95% bound", "Cash below zero", "Refused in launch week",
                  "Refused over 90 days", "Worst market", "Lowest NAV, 1st percentile", "Bad debt, 90 days", "Spread income, 90 days", "Median NAV, day 90"], body)


def total_section(results: Path, flow: str) -> list[str]:
    name = "total_genesis.csv" if flow == "current" else "total_genesis_target.csv"
    body = []
    for t in TIERS:
        path = results / f"tier{t}" / name
        if not path.exists():
            continue
        for r in rows(path):
            market, share = worst(r)
            body.append([t, usd(float(r["total_floor"])), pct(float(r["p_ever"])), pct(float(r["refused_share_week1"]), 2), pct(float(r["refused_share_directional"])),
                         f"{pct(share)} ({market})", usd(float(r["max_gross_exposure_p50"]))])
    return table(["Tier", "Total floor", "NAV below zero", "Refused in launch week", "Refused over 90 days", "Worst market", "Median of the largest gross exposure"], body)


def proposal_section(results: Path) -> list[str]:
    path = results / "proposal.json"
    if not path.exists():
        return []
    prop = json.loads(path.read_text())
    body = []
    for key, c in prop.items():
        if c is None or not (key.endswith("@0.01") or key.endswith("@0.01@target")):
            continue
        body.append([key, c["family"], c["level"], usd(next(iter(c["rows"].values()))["total_floor"]), "yes" if c["serves_flow"] else "no", pct(c["worst_market_refusal"])])
    return table(["Measure and target", "Floor set", "Level", "Total floor", "Every market under 1% refused", "Worst market refused"], body)


def income_section(results: Path, disc: dict) -> list[str]:
    path = results / "income.json"
    if not path.exists():
        return []
    out = json.loads(path.read_text())
    body = []
    for flow in ("current", "target"):
        for t in TIERS:
            r = out.get(f"tier {t}, {flow}")
            if r is None:
                continue
            row = r["row"]
            dist = row["distributed_mean"]
            body.append([f"{t} ({label(disc[t])})", flow, usd(r["retained_nav"]), usd(row["spread_income_mean"]), usd(row["fee_mean"]), usd(dist),
                         usd(OPERATOR_SHARE * dist / DAYS), pct(row["refused_share_directional"]), usd(row["bad_debt_mean"])])
    return table(["Tier", "Flow", "Retained NAV", "Spread income, 90 days", "Profit fees", "Distributed", "Honest share a day", "Refused", "Bad debt"], body)


def loss_rate(d: str, name: str) -> dict | None:
    path = LOSS_RATE / f"discount_{d}" / name
    return json.loads(path.read_text()) if path.exists() else None


def trigger_section(disc: dict) -> list[str]:
    """Returns two tables, one for the proposed trigger and one for the alternative. Each has one row for each flow and discount.
    The trigger depends only on the margin that the flow posts, and not on the tier."""
    body, alt = [], []
    shares = sorted({disc[t] for t in TIERS} | {d / 100 for d in CURVE})
    for flow in ("current", "target"):
        for share in shares:
            d = pct_tag(share)
            rec, honest = loss_rate(d, "recommended.json"), loss_rate(d, f"honest_{flow}.json")
            stress = loss_rate(d, f"stress_{flow}.json")
            if rec is None or honest is None or stress is None:
                continue
            for name, sink in ((TRIGGER, body), (ALTERNATIVE, alt)):
                x = rec["flows"][flow][name]
                loss = {k: v["house_loss"] for k, v in x["stress"].items()}
                sink.append([label(share), flow, usd(honest["house"]["income_per_day"]), pct(x["fire_share"]), pct(x["raised_share"]),
                             f"{x['episodes_a_year']:.0f}", usd(x["daily_room_mean"]), usd(x["daily_room_p95"]), usd(loss["pre_opened"]), usd(loss["per_spell"]),
                             usd(stress["untriggered"]["pre-opened, from the last repricing"]["house_loss"])])
    header = ["Margin discount", "Flow", "Honest income a day", "Hours it fires in", "Time at level 2", "Raised periods a year", "Room a day, mean", "Room a day, 95th",
              "Pairs opened ahead, under it", "Pairs per spell, under it", "Pairs opened ahead, no trigger"]
    return ["### The proposed trigger: the day's marked loss above zero", ""] + table(header, body) + [
        "### The 60-minute alternative: 22.5 bps of the total cap", ""] + table(header, alt)


CURVE = (0, 5, 10, 15, 20, 30)


def curve_section() -> list[str]:
    """Returns the table of the pairs opened ahead on 2025-10-10 on BTC-USD and ETH-USD, at each discount, under the proposed trigger and with no trigger.

    The pairs post margin at the first band less the discount. The first band is 1%."""
    body = []
    for d in CURVE:
        cells = [label(d / 100), pct(0.01 * (1 - d / 100), 2)]
        for flow in ("current", "target"):
            tag = pct_tag(d / 100)
            rec, stress = loss_rate(tag, "recommended.json"), loss_rate(tag, f"stress_{flow}.json")
            if rec is None or stress is None:
                cells += ["not run", "not run"]
                continue
            cells += [usd(rec["flows"][flow][TRIGGER]["stress"]["pre_opened"]["house_loss"]),
                      usd(stress["untriggered"]["pre-opened, from the last repricing"]["house_loss"])]
        body.append(cells)
    return table(["Discount", "Pairs' margin", "Current flow, under the trigger", "Current flow, no trigger", "Target flow, under the trigger", "Target flow, no trigger"], body)


BUDGETS = (15e6, 20e6, 25e6, 30e6)


def carried(points: list[tuple[int, float]], budget: float, full: int, want: tuple[int, ...] | None = None) -> float | None:
    """Returns the discount, in per cent, at which a loss that rises with the discount first reaches `budget`.

    The loss is interpolated linearly between the runs in `points`, which are pairs of a discount and a loss. The
    function returns `None` in four cases. There are fewer than two runs. The first run is not at a discount of zero. The last run is below `full`
    per cent. Or `want` is given and the discounts of the runs are not exactly `want`. The function therefore never
    interpolates over a missing baseline run or a missing middle run. It returns 0 when the loss is over the budget
    with no discount. It returns infinity when the loss stays within the budget across all the runs."""
    if len(points) < 2 or points[0][0] != 0 or points[-1][0] < full or (want is not None and tuple(d for d, _ in points) != want):
        return None
    if points[0][1] > budget:
        return 0.0
    for (d0, l0), (d1, l1) in zip(points, points[1:]):
        if l0 <= budget < l1:
            return d0 + (d1 - d0) * (budget - l0) / (l1 - l0)
    return float("inf")


def bracket(points: list[tuple[int, float]], budget: float) -> str:
    """Returns a text that names the run before the loss first passes `budget`, and the first run over it.

    When the first run is already over the budget, the text names that run as over. When no run passes the budget, it
    names the last run as within."""
    if points[0][1] > budget:
        return f"{points[0][0]}% over"
    for (d0, _), (d1, l1) in zip(points, points[1:]):
        if l1 > budget:
            return f"{d0}% within, {d1}% over"
    return f"{points[-1][0]}% within"


def budget_section() -> list[str]:
    """Returns the table of the discount that the pairs opened ahead on 2025-10-10 can carry under the proposed trigger, for each stress-day budget."""
    body = []
    for budget in BUDGETS:
        cells = [usd(budget)]
        for flow in ("current", "target"):
            pts = []
            for d in CURVE:
                rec = loss_rate(pct_tag(d / 100), "recommended.json")
                if rec is not None:
                    pts.append((d, rec["flows"][flow][TRIGGER]["stress"]["pre_opened"]["house_loss"]))
            d = carried(pts, budget, CURVE[-1], CURVE)
            if d is None:
                cells.append("not measured")
                continue
            held = f"{CURVE[-1]}% or more" if d == float("inf") else f"{d:.0f}%"
            cells.append(f"{held} ({bracket(pts, budget)})")
        body.append(cells)
    return table(["Stress-day budget", "Discount carried, current flow", "Discount carried, target flow"], body)


def gaps_section(results: Path) -> list[str]:
    path = results / "session_gaps.csv"
    if not path.exists():
        return []
    body = []
    for market in GAP_MARKETS:
        line = [market]
        for r in (x for x in rows(path) if x["symbol"] == market and x["kind"] == "weekend"):
            line.append(f"{float(r['margin']) * 100:.2f}%: {float(r['payoff_bps_year']):+.0f}")
        body.append(line)
    return table(["Market"] + [f"Tier {t}, margin: payoff bps a year" for t in TIERS], body)


def saved_discounts(results: Path) -> dict[int, float]:
    """Returns each tier's margin discount as the run that wrote `results` set it, read from `discounts.json`. The function exits with an error when the directory has no such file."""
    saved = results / "discounts.json"
    if not saved.exists():
        raise SystemExit(f"{saved} is missing: the report reads the discounts its run set")
    return {int(t): float(d) for t, d in json.loads(saved.read_text()).items()}


def describe(disc: dict[int, float]) -> str:
    """Returns a sentence that states the margin discounts of tiers 1 to 3, as the run set them."""
    shares = ", ".join(label(disc[t]) for t in TIERS[1:-1]) + f" and {label(disc[TIERS[-1]])}"
    return f"Tiers 1 to 3 take {shares} off every band of the initial requirement"


def write(results: Path) -> str:
    disc = saved_discounts(results)
    out = ["# Tier margin discounts", "",
           f"Tier 0 trades at each market's own bands. {describe(disc)}; close-outs read the",
           "market's own bands. Every stage runs with every account at the one tier, as the launch caps study runs its two ends,",
           "and each tier also carries its own best-price size and fee past the curve, which the floor, income and weekend tables include.", "",
           "## The launch floors at each tier, current flow", ""]
    out += floors_section(results, "current", disc)
    out += ["## The launch floors at each tier, target flow", ""] + floors_section(results, "target", disc)
    out += ["## The total floor under the launch market floors, current flow", ""] + total_section(results, "current")
    out += ["## The total floor under the launch market floors, target flow", ""] + total_section(results, "target")
    out += ["## The floors the study proposes over the four tiers", ""] + proposal_section(results)
    out += ["## Retained NAV and the honest share", ""] + income_section(results, disc)
    out += ["## The level 2 loss trigger", ""] + trigger_section(disc)
    out += ["## 2025-10-10's pairs opened ahead, house loss by discount", ""] + curve_section()
    out += ["## The discount a stress-day budget allows", ""] + budget_section()
    out += ["## Weekend pairs across session gaps, payoff in bps of a leg a year", ""] + gaps_section(results)
    text = "\n".join(out) + "\n"
    (results / "report.md").write_text(text)
    return text

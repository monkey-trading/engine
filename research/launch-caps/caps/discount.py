"""`results/discount/report.md`: #1589's tiers (tier 0 at each market's own bands, tiers 1 to 3 at a discount on them) against
the house cap floors, the retained NAV and the level 2 loss trigger, from the stages' results and the loss-rate trigger study's."""

import csv
import json
from pathlib import Path

from caps.common import RESEARCH
from caps.report import OPERATOR_SHARE, DAYS, pct, table, usd

TIERS = (0, 1, 2, 3)
DISCOUNTS = {0: 0.0, 1: 0.10, 2: 0.20, 3: 0.30}  # the design's; `write` reads the run's own from `discounts.json`
LOSS_RATE = RESEARCH / "loss-rate-trigger" / "results"
TRIGGER = "a day, zero"
ALTERNATIVE = "60 minutes, 22.5 bps of the total cap"
GAP_MARKETS = ("EUR-USD", "US500", "US100", "JP225", "XAG-USD", "XAU-USD", "WTI")


def rows(path: Path) -> list[dict]:
    with path.open() as fh:
        return list(csv.DictReader(fh))


def row_of(path: Path, family: str, level: float = 0.0) -> dict | None:
    return next((r for r in rows(path) if r["family"] == family and float(r["level"]) == level), None)


def worst(row: dict) -> tuple[str, float]:
    refused = json.loads(row["refused_by_market"])
    market = max(refused, key=refused.get)
    return market, refused[market]


def floors_section(results: Path, flow: str) -> list[str]:
    name = "joint.csv" if flow == "current" else "joint_target.csv"
    body = []
    for t in TIERS:
        path = results / f"tier{t}" / name
        r = row_of(path, "genesis") if path.exists() else None
        if r is None:
            continue
        market, share = worst(r)
        body.append([t, pct(DISCOUNTS[t], 0), usd(float(r["total_floor"])), pct(float(r["p_ever"])), pct(float(r["p_ever_upper"])), pct(float(r["p_short"])),
                     pct(float(r["refused_share_week1"]), 1), pct(float(r["refused_share_directional"])), f"{pct(share)} ({market})",
                     usd(float(r["min_nav_p01"])), usd(float(r["bad_debt_mean"])), usd(float(r["spread_income_mean"])), usd(float(r["nav_end_p50"]))])
    return table(["Tier", "Margin discount", "Market floors", "NAV below zero", "One-sided 95% bound", "Cash below zero", "Refused in launch week",
                  "Refused over 90 days", "Worst market", "Lowest NAV, 1st percentile", "Bad debt, 90 days", "Spread income, 90 days", "Median NAV, day 90"], body)


def total_section(results: Path) -> list[str]:
    body = []
    for t in TIERS:
        path = results / f"tier{t}" / "total_genesis.csv"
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


def income_section(results: Path) -> list[str]:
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
            body.append([f"{t} ({pct(DISCOUNTS[t], 0)})", flow, usd(r["retained_nav"]), usd(row["spread_income_mean"]), usd(row["fee_mean"]), usd(dist),
                         usd(OPERATOR_SHARE * dist / DAYS), pct(row["refused_share_directional"]), usd(row["bad_debt_mean"])])
    return table(["Tier", "Flow", "Retained NAV", "Spread income, 90 days", "Profit fees", "Distributed", "Honest share a day", "Refused", "Bad debt"], body)


def loss_rate(d: int, name: str) -> dict | None:
    path = LOSS_RATE / f"discount_{d}" / name
    return json.loads(path.read_text()) if path.exists() else None


def trigger_section() -> list[str]:
    body, alt = [], []
    for flow in ("current", "target"):
        for t in TIERS:
            d = round(100 * DISCOUNTS[t])
            rec, honest = loss_rate(d, "recommended.json"), loss_rate(d, f"honest_{flow}.json")
            stress = loss_rate(d, f"stress_{flow}.json")
            if rec is None or honest is None or stress is None:
                continue
            for name, sink in ((TRIGGER, body), (ALTERNATIVE, alt)):
                x = rec["flows"][flow][name]
                loss = {k: v["house_loss"] for k, v in x["stress"].items()}
                sink.append([f"{t} ({pct(DISCOUNTS[t], 0)})", flow, usd(honest["house"]["income_per_day"]), pct(x["fire_share"]), pct(x["raised_share"]),
                             f"{x['episodes_a_year']:.0f}", usd(x["daily_room_mean"]), usd(x["daily_room_p95"]), usd(loss["pre_opened"]), usd(loss["per_spell"]),
                             usd(stress["untriggered"]["pre-opened, from the last repricing"]["house_loss"])])
    header = ["Accounts at tier", "Flow", "Honest income a day", "Hours it fires in", "Time at level 2", "Raised periods a year", "Room a day, mean", "Room a day, 95th",
              "Pairs opened ahead, under it", "Pairs per spell, under it", "Pairs opened ahead, no trigger"]
    return ["### The proposed trigger: the day's marked loss above zero", ""] + table(header, body) + [
        "### The 60-minute alternative: 22.5 bps of the total cap", ""] + table(header, alt)


CURVE = (0, 5, 10, 15, 20, 30)


def curve_section() -> list[str]:
    """2025-10-10's pairs opened ahead on BTC-USD and ETH-USD at each discount, under the proposed trigger and with none: the
    pairs post margin at the first band less the discount (1% less)."""
    body = []
    for d in CURVE:
        cells = [pct(d / 100, 0), pct(0.01 * (1 - d / 100), 2)]
        for flow in ("current", "target"):
            rec, stress = loss_rate(d, "recommended.json"), loss_rate(d, f"stress_{flow}.json")
            if rec is None or stress is None:
                cells += ["", ""]
                continue
            cells += [usd(rec["flows"][flow][TRIGGER]["stress"]["pre_opened"]["house_loss"]),
                      usd(stress["untriggered"]["pre-opened, from the last repricing"]["house_loss"])]
        body.append(cells)
    return table(["Discount", "Pairs' margin", "Current flow, under the trigger", "Current flow, no trigger", "Target flow, under the trigger", "Target flow, no trigger"], body)


BUDGETS = (15e6, 20e6, 25e6, 30e6)


def carried(points: list[tuple[int, float]], budget: float) -> float | None:
    """The discount, in per cent, at which a loss that rises with it first reaches `budget`, linear between the points run:
    0 when it is over the budget with no discount, None while it stays within the budget across them all or has no points."""
    if not points:
        return None
    if points[0][1] > budget:
        return 0.0
    for (d0, l0), (d1, l1) in zip(points, points[1:]):
        if l0 <= budget < l1:
            return d0 + (d1 - d0) * (budget - l0) / (l1 - l0)
    return None


def budget_section() -> list[str]:
    """The discount that 2025-10-10's pairs opened ahead, under the proposed trigger, can carry for a stress-day budget."""
    body = []
    for budget in BUDGETS:
        cells = [usd(budget)]
        for flow in ("current", "target"):
            pts = []
            for d in CURVE:
                rec = loss_rate(d, "recommended.json")
                if rec is not None:
                    pts.append((d, rec["flows"][flow][TRIGGER]["stress"]["pre_opened"]["house_loss"]))
            d = carried(pts, budget)
            cells.append("30% or more" if d is None else f"{d:.0f}%")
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


def write(results: Path) -> str:
    saved = results / "discounts.json"
    if saved.exists():
        DISCOUNTS.update({int(t): d for t, d in json.loads(saved.read_text()).items()})
    out = ["# Tier margin discounts (#1589)", "",
           "Tier 0 trades at each market's own bands. Tiers 1 to 3 take 10%, 20% and 30% off every band of the initial requirement; close-outs read the",
           "market's own bands. Every stage runs with every account at the one tier, as the launch caps study runs its two ends,",
           "and each tier also carries its own best-price size and fee past the curve, which the floor, income and weekend tables include.", "",
           "## The launch floors at each tier, current flow", ""]
    out += floors_section(results, "current")
    out += ["## The launch floors at each tier, target flow", ""] + floors_section(results, "target")
    out += ["## The total floor under the launch market floors", ""] + total_section(results)
    out += ["## The floors the study proposes over the four tiers", ""] + proposal_section(results)
    out += ["## Retained NAV and the honest share", ""] + income_section(results)
    out += ["## The level 2 loss trigger", ""] + trigger_section()
    out += ["## 2025-10-10's pairs opened ahead, house loss by discount", ""] + curve_section()
    out += ["## The discount a stress-day budget allows", ""] + budget_section()
    out += ["## Weekend pairs across session gaps, payoff in bps of a leg a year", ""] + gaps_section(results)
    text = "\n".join(out) + "\n"
    (results / "report.md").write_text(text)
    return text

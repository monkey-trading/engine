"""Writes the per-market report and the two figures from the study's machine-readable results.

The module reads `results/ceilings.json` and `results/market_statistics.json`, which `calibrate.py` and `run.py`
write. It writes `results/report.md`, `results/ceilings_vs_need.png` and `results/hourly_tails.png`. A market with
no proposed ceiling is marked as blocked in the report and is left out of both figures.

The module does not compute the results, which `calibrate.py` does. It states and plots what the result files hold,
and it derives summary figures from them, such as counts, shares, maxima and ratios.
"""

import csv
import json
import os
import tempfile
from pathlib import Path

# Matplotlib draws to files with no display, and it keeps its cache in a temporary directory when the caller sets
# none. The temporary directory is removed when the process exits.
os.environ.setdefault("MPLBACKEND", "Agg")
if "MPLCONFIGDIR" not in os.environ:
    _CONFIG_DIR = tempfile.TemporaryDirectory(prefix="close-spread-matplotlib-")
    os.environ["MPLCONFIGDIR"] = _CONFIG_DIR.name
import matplotlib.pyplot as plt
import numpy as np

ROOT = Path(__file__).resolve().parent
RESULTS = ROOT / "results"
# The colours of the figures.
BLUE, ORANGE, GREY = "#174d91", "#ba4d22", "#7a7f87"


def percent(value):
    """Returns `value`, a fraction, as a percentage with two decimals, or `n/a` when `value` is `None`."""
    return "n/a" if value is None else f"{value * 100:.2f}%"


def table(rows):
    """Returns the lines of the per-market table of the report, in Markdown.

    A market with no proposed ceiling has a row that says `Blocked`.
    """
    lines = ["| Market | Class | Divergence | Hourly p99 (cal. upper) | Need | Calibration-only | Proposed | % of min margin | Validation hours over calibration-only | Confidence |",
             "|---|---|---:|---:|---:|---:|---:|---:|---:|---|"]
    for row in rows:
        if row["proposed_ceiling_bps"] is None:
            lines.append(f"| {row['symbol']} | {row['asset_class']} | | | | | Blocked | | | none |")
            continue
        lines.append(
            f"| {row['symbol']} | {row['asset_class']} | {row['max_divergence_bps']} | "
            f"{row['calibration_hourly_p99_upper_bps']:.0f} | {row['need_bps']:.1f} | "
            f"{row['calibration_only_ceiling_bps']} | **{row['proposed_ceiling_bps']}** | "
            f"{row['ceiling_percent_of_min_margin']:.1f}% | "
            f"{percent(row['validation_hours_over_calibration_ceiling'])} | {row['confidence']} |")
    return lines


def write_report(data):
    """Writes `results/report.md` from the result dictionary `data`, which `calibrate.py` builds.

    The report states each figure from `data`, so it changes whenever the results change.
    """
    rows = data["markets"]
    live = [row for row in rows if row["proposed_ceiling_bps"] is not None]
    uncovered = [row["symbol"] for row in live if not row["validation_covered_by_calibration_ceiling"]]
    registry, reversals = data["registry_vs_global"], data["reversal_summary"]
    at_floor, gap = data["reversal_summary_if_every_ceiling_were_its_floor"], data["gap_comparison"]
    objective = data["objective"]
    low, high = objective["floor_range_bps"]
    floor_rows = [row for row in live if row["ceiling_binding_constraint"] == "launch charge"]
    floor_bound = ", ".join(row["symbol"] for row in floor_rows)

    def burden(row):
        return row["proposed_ceiling_bps"] / row["min_initial_margin_bps"]

    widest = max(floor_rows, key=burden, default=None)
    floor_note = (f" Floor-bound ceilings ({floor_bound}) sit at their markets' launch close charges, at most "
                  f"{burden(widest) * 100:.0f}% of the smallest "
                  "initial margin, so the launch parameters themselves already cost them that share of margin to "
                  "close a first-band position at the top stress level: an owner decision for the launch stress "
                  "minimum and spread bands, not for the ceiling.") if widest is not None else ""
    gap_note = (f"in a 5% gap on {gap['market']}, an uncapped {gap['uncapped_close_charge_bps']}-bp close charge "
                f"cuts the zero-capital house "
                f"shortfall by {gap['shortfall_reduction_min'] * 100:.0f}% to {gap['shortfall_reduction_max'] * 100:.0f}% "
                f"while costing the trader {gap['trader_cost_ratio']:.0f} times as much."
                if gap["market"] is not None else f"the gap comparison is skipped ({gap['skipped']}).")
    top_classes = ", ".join(f"{name} {value['share'] * 100:.0f}%" for name, value in reversals["top"].items()
                            if isinstance(value, dict))
    classes = ", ".join(f"{name} {low}" if low == high else f"{name} {low}-{high}"
                        for name, (low, high) in registry["class_ranges_bps"].items())
    lines = [
        "# Close-spread ceilings: results", "",
        f"{len(live)} of {len(rows)} launch markets have a proposed ceiling "
        f"({len(rows) - len(live)} blocked). By class, in basis points: {classes}.",
        "Nothing here is adopted: the burden limit, the floor and the tail statistic are the owner's to approve.", "",
        "A ceiling is the most an operator may ever charge to close, not a forecast of price moves. From V52 a",
        "close is charged a stress minimum, a toxicity add-on (waived on a liquidation) and the size spread on the",
        "slice it closes. The minimum and add-on cover one risk: the index being stale or off the true price when a",
        "client closes. The engine bounds that risk per market in its price rules, so the need is", "",
        "`need = (max_divergence_bps + 1) + hourly tail move * sqrt(max_age_ms / 1 hour)`", "",
        f"The ceiling is the smallest multiple of {objective['step_bps']} bps at or above the need, never below "
        f"the market's launch close charge: the {objective['stress_and_toxicity_bps']}-bp widest stress minimum "
        "and top toxicity add-on, plus the market's first spread band at the widest size multiplier, in tenths "
        f"of a bp rounded up to a whole bp ({low} to {high} bps). From V52 the engine refuses a ceiling below it, "
        "and on a first-band close at the launch parameters the clamp removes at most what the engine's upward "
        "rounding adds. The tail "
        "move is the upper end of the "
        "weekly block-bootstrap interval of the calibration sample's hourly p99 of the in-bar move (the open against the previous close is left out). Hourly bars are scaled to the "
        "one-second quote age by square-root-of-time, an assumption no hourly data can test.", "",
        "Gaps, closures and contract rolls are not in the need: a price jump is not a spread. They move margin and "
        "close-out risk, which `ceiling_effects.csv` shows a close spread cannot repair: " + gap_note, "",
        "![Ceilings against the reference-risk need](ceilings_vs_need.png)", "",
        "## Per-market ceilings (basis points of the index price)", ""]
    lines += table(rows)
    lines += [
        "",
        "Method and test: the method is fixed on the calibration sample (2024-10-28 to 2026-04-27) and tested on "
        "the later validation sample (to 2026-10-12). "
        + (f"The calibration-only ceiling covers the validation need for {len(live) - len(uncovered)} of "
           f"{len(live)} markets; {', '.join(uncovered)} did not" if uncovered else "It covers every market")
        + ", so the proposed value refits on the larger of the two tails (in-sample on the validation tail). Over the "
        "validation hours, the share whose need would exceed the calibration-only ceiling is at most "
        f"{max(row['validation_hours_over_calibration_ceiling'] for row in live) * 100:.2f}%. A market at its floor "
        "fails the test whenever its validation need exceeds its launch charge, so the count of markets whose "
        f"calibration-only ceiling is above its floor ({objective['markets_set_by_method']}) is not the "
        "population that can fail it.", "",
        "Burden: every proposed ceiling is at most "
        f"{max(row['ceiling_percent_of_min_margin'] for row in live):.0f}% of the market's smallest initial margin "
        f"(limit {objective['burden_limit_percent_of_min_initial_margin']}%)." + floor_note,
        "",
        "Sensitivity: doubling the volatility input raises "
        f"{sum(row['ceiling_if_volatility_doubled_bps'] > row['proposed_ceiling_bps'] for row in live)} ceilings, by at "
        f"most {max(row['ceiling_if_volatility_doubled_bps'] - row['proposed_ceiling_bps'] for row in live)} bps. The "
        "divergence limit in the genesis price rules, not volatility, sets most of each ceiling.", "",
        "## What the choices cost", "",
        f"Registry against one global value: a single value must be at least {registry['global_value_bps']} bps "
        f"(the largest market), which costs {len(registry['markets_whose_global_burden_exceeds_limit'])} of "
        f"{registry['markets_total']} markets more than the burden limit, up to "
        f"{registry['global_burden_percent_of_min_margin_worst']:.0f}% of margin. At the strictest value "
        f"({registry['strictest_ceiling_bps']} bps) {registry['markets_above_strictest']} markets would need more "
        "than they may charge.", "",
        "Reversal blending (grid of 6 position sizes and 4 opening fractions per market and stress level, priced "
        "as V52 prices them, closing slice included, against each market's proposed ceiling): the share of "
        "reversals whose blended spread exceeds the ceiling, which the engine refuses, is "
        f"{reversals['calm']['share'] * 100:.1f}% at calm, {reversals['elevated']['share'] * 100:.1f}% at the "
        f"elevated level and {reversals['top']['share'] * 100:.1f}% at the top level (by class: {top_classes}). "
        "A pure close of the same positions pays more than its ceiling, which clamps it, in "
        f"{reversals['calm']['pure_close_clamped_share'] * 100:.1f}%, "
        f"{reversals['elevated']['pure_close_clamped_share'] * 100:.1f}% and "
        f"{reversals['top']['pure_close_clamped_share'] * 100:.1f}% of positions: the floor covers a first-band "
        "close, and a larger one reaches higher bands. "
        "This is a grid, not a flow distribution. With every ceiling at its market's floor instead, the reversal "
        f"shares are {at_floor['calm']['share'] * 100:.1f}%, {at_floor['elevated']['share'] * 100:.1f}% and "
        f"{at_floor['top']['share'] * 100:.1f}%.",
        "", f"Rounding: see `rounding` in `ceilings.json`. At an index of 0.65 units one raw unit is "
        f"{10_000 / 650_000_000:.6f} bp; a seeded search of 20,000 pure closes found at most "
        f"{data['pure_close_excess_atoms_seeded']} raw unit above the exact bound. A floor to the exact bound makes "
        f"a close free only below {10_000 // registry['strictest_ceiling_bps'] + 1} raw units at the strictest "
        f"ceiling ({registry['strictest_ceiling_bps']} bps).", "",
        "## Evidence and limits", "",
        "- Data: the 102-week hourly grid inherited from the exposure-cap study, a transformed proxy with selected "
        "gaps removed. See [the source audit](../source-audit.md) for providers, dates, time zones, checksums, "
        "licensing and what is missing.",
        "- Nothing measures execution-horizon staleness or source divergence; the genesis limits stand in for it. "
        "That is why every confidence is at most moderate and DE40 and UK100 (cash-index proxies) are low.",
        "- Calm and stressed periods are both in the grid, but unseen tails, venue outages and proxy errors are not "
        "covered, and no historical calibration guarantees future outcomes.",
        "- The sweep conditions on two existing isolated positions and one price jump; it is not a "
        "cross-margin or admission simulation, and scenario counts are not probabilities.",
        "- Engine agreement: 13 vectors compare the V17 pricing model with `Engine::apply` fills at V17 and V21, "
        "and 26 compare the V52 model at V52 (`cargo test -p engine-core --test close_spread_calibration`).", ""]
    (RESULTS / "report.md").write_text("\n".join(lines))


def plots(data, statistics):
    """Writes the ceilings figure and the hourly-tails figure, and returns the market labels that each plots.

    The ceilings figure compares each proposed ceiling with the need, the calibration-only ceiling and the floor. The
    hourly-tails figure shows each market's calibration and validation hourly p99 and the calibration bootstrap
    interval. Both figures leave out a market with no proposed ceiling.
    """
    rows = [row for row in data["markets"] if row["proposed_ceiling_bps"] is not None]
    ceiling_labels = [row["symbol"] for row in rows]
    proposed = set(ceiling_labels)
    y = np.arange(len(rows))
    fig, ax = plt.subplots(figsize=(10, 12))
    ax.barh(y, [row["proposed_ceiling_bps"] for row in rows], color=BLUE, alpha=.85, label="Proposed ceiling")
    ax.scatter([row["need_bps"] for row in rows], y, color=ORANGE, marker="D", s=22, label="Reference-risk need")
    ax.scatter([row["calibration_only_ceiling_bps"] for row in rows], y, color="white", edgecolor=GREY, s=14,
               label="Calibration-only ceiling", zorder=3)
    ax.scatter([row["floor_bps"] for row in rows], y, color=GREY, marker="|", s=120,
               label="Launch close charge (floor)", zorder=3)
    ax.set(yticks=y, yticklabels=ceiling_labels, xlabel="basis points of the index price",
           title="Proposed close-spread ceilings")
    ax.invert_yaxis()
    ax.grid(axis="x", alpha=.2)
    ax.legend(loc="lower right", fontsize=8)
    fig.tight_layout()
    fig.savefig(RESULTS / "ceilings_vs_need.png", dpi=150, metadata={"Software": "close-spread-calibration"})
    plt.close(fig)
    items = [item for item in statistics["markets"]
             if item["calibration"].get("hourly_p99_week_block_bootstrap") is not None
             and item["market"]["symbol"] in proposed]
    tail_labels = [item["market"]["symbol"] for item in items]
    y = np.arange(len(items))
    calibration = np.array([item["calibration"]["abs_hourly_p99_bps"] for item in items])
    validation = np.array([item["validation"]["abs_hourly_p99_bps"] for item in items])
    low = np.array([item["calibration"]["hourly_p99_week_block_bootstrap"]["p025_bps"] for item in items])
    high = np.array([item["calibration"]["hourly_p99_week_block_bootstrap"]["p975_bps"] for item in items])
    fig, ax = plt.subplots(figsize=(10, 12))
    ax.hlines(y, low, high, color="#5b75a6", alpha=.65, label="Calibration weekly bootstrap 2.5-97.5%")
    ax.scatter(calibration, y, label="Calibration hourly p99", s=20, color=BLUE)
    ax.scatter(validation, y, label="Validation hourly p99", s=20, marker="x", color=ORANGE)
    ax.set(yticks=y, yticklabels=tail_labels, xlabel="Absolute in-bar move, close against open (basis points)",
           title="Inherited hourly tails: the volatility input")
    ax.invert_yaxis()
    ax.grid(axis="x", alpha=.2)
    ax.legend(loc="upper right", fontsize=8)
    fig.tight_layout(rect=(0, .035, 1, 1))
    fig.text(.5, .008, "Hourly in-bar moves of transformed proxy data; not execution-horizon evidence.",
             ha="center", fontsize=8)
    fig.savefig(RESULTS / "hourly_tails.png", dpi=150, metadata={"Software": "close-spread-calibration"})
    plt.close(fig)
    return ceiling_labels, tail_labels


if __name__ == "__main__":
    data = json.loads((RESULTS / "ceilings.json").read_text())
    statistics = json.loads((RESULTS / "market_statistics.json").read_text())
    write_report(data)
    plots(data, statistics)
    print(f"report and two figures written for {len(data['markets'])} markets; nothing adopted")

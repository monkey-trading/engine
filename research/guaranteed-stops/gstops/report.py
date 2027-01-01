"""Writes `results/report.md`, which collects the tables of the stages' results in one Markdown file."""

from gstops import io
from gstops.common import RESULTS, launch_markets


def table(header: list[str], rows: list[list]) -> str:
    """Returns a Markdown table with the column names `header` and the rows `rows`."""
    out = ["| " + " | ".join(header) + " |", "| " + " | ".join("---" for _ in header) + " |"]
    out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows]
    return "\n".join(out)


def f(x, digits=1) -> str:
    """Returns `x` with `digits` decimal places, or an empty string for an empty value, `None` or NaN."""
    return "" if x in ("", None) or x != x else f"{x:.{digits}f}"


def gap_section() -> str:
    """Returns the sections on closure gaps, the long-history tail ratio and intraday jumps."""
    gaps = io.read_rows("gaps.csv")
    rows = []
    for m in launch_markets():
        s = m["symbol"]
        mine = [r for r in gaps if r["symbol"] == s]
        if m["asset_class"] == "equity":
            for r in mine:
                if r["kind"] in ("overnight", "weekend", "earnings", "all_but_earnings"):
                    rows.append([s, r["source"], r["kind"], r["n"], f(r.get("down_q990")), f(r.get("down_q995")), f(r.get("down_max")), f(r.get("up_q990")), f(r.get("up_max"))])
        else:
            for r in mine:
                if r["kind"] in ("weekend", "overnight", "holiday", "long_weekend") and r["n"] >= 5:
                    rows.append([s, r["source"], r["kind"], r["n"], f(r.get("down_q990")), f(r.get("down_q995")), f(r.get("down_max")), f(r.get("up_q990")), f(r.get("up_max"))])
    head = ["Market", "Source", "Kind", "n", "Down 99% bps", "Down 99.5% bps", "Down max bps", "Up 99% bps", "Up max bps"]
    tail = [[r["symbol"], r["class"], r["n_long"], r["n_window"], f(r["q_long"] * 1e4), f(r["q_window"] * 1e4), f(r["ratio"], 2)] for r in io.read_rows("tail_ratio.csv")]
    jumps = [[r["symbol"], r["open_hours"], f(r["median_range_bps"]), r["jump_hours"], f(r["jump_hours_per_year"]), f(r["q999_hour_move_bps"]), f(r["max_hour_range_bps"])] for r in io.read_rows("jumps.csv")]
    return ("## Closure gaps\n\n" + table(head, rows) + "\n\n## Long-history tail ratio (daily closes, closure-spanning)\n\n"
            + table(["Market", "Class", "n long", "n window", "99% long bps", "99% window bps", "Ratio"], tail)
            + "\n\n## Intraday jumps (hourly bars)\n\n"
            + table(["Market", "Open hours", "Median hour range bps", "Jump hours", "Jump hours a year", "99.9% hour move bps", "Max hour range bps"], jumps))


def premium_section() -> str:
    """Returns the section on the premium and minimum distance, with its three sensitivity tables."""
    rows = [[r["symbol"], f(r["kappa"], 2), f(r["closing_spread_bps"]), f(r.get("min_distance_bps"), 0), f(r.get("premium_bps")), f(r.get("average_bps")), f(r.get("gap_timed_bps")),
             f(r.get("earnings_timed_bps")), f(r.get("max_distance_bps"), 0), f(r.get("overcharge_at_next"), 2), f(r.get("worst_undercharge"), 2)] for r in io.read_rows("premium.csv")]
    selection = io.read_rows("premium_selection.csv")
    picks = sorted({r["gap_timed_share"] for r in selection})
    sel_rows = []
    for s in dict.fromkeys(r["symbol"] for r in selection):
        cells = []
        for sel in picks:
            r = next(x for x in selection if x["symbol"] == s and x["gap_timed_share"] == sel)
            cells.append(f"{f(r.get('min_distance_bps'), 0) or '-'} / {f(r.get('premium_bps')) or '-'}")
        sel_rows.append([s, *cells])
    sens = io.read_rows("premium_sensitivity.csv")
    shares = sorted({r["share_of_distance"] for r in sens})
    s_rows = []
    for s in dict.fromkeys(r["symbol"] for r in sens):
        cells = []
        for sh in shares:
            r = next(x for x in sens if x["symbol"] == s and x["share_of_distance"] == sh)
            cells.append(f"{f(r.get('min_distance_bps'), 0) or '-'} / {f(r.get('premium_bps')) or '-'}")
        s_rows.append([s, *cells])
    hold = io.read_rows("premium_hold.csv")
    holds = sorted({r["hold_days"] for r in hold})
    hold_rows = []
    for s in dict.fromkeys(r["symbol"] for r in hold):
        cells = []
        for h in holds:
            r = next(x for x in hold if x["symbol"] == s and x["hold_days"] == h)
            cells.append(f"{f(r.get('min_distance_bps'), 0) or '-'} / {f(r.get('premium_bps')) or '-'}")
        hold_rows.append([s, *cells])
    return ("## Premium and minimum distance\n\n"
            + table(["Market", "Tail ratio", "Close spread bps", "Min distance bps", "Premium bps", "Random entries bps", "Gap-timed bps", "Earnings-timed bps", "Fixed-premium max distance bps", "Premium over cost at next distance", "Worst, wider"], rows)
            + "\n\nMinimum distance (bps) and premium (bps) at each share of distance:\n\n" + table(["Market", *[f"{sh:.2f}" for sh in shares]], s_rows)
            + "\n\nMinimum distance (bps) and premium (bps) at each share of stops timed to a gap:\n\n" + table(["Market", *[f"{p:.2f}" for p in picks]], sel_rows)
            + "\n\nMinimum distance (bps) and premium (bps) with random entries held this many days:\n\n" + table(["Market", *[f"{h:g}" for h in holds]], hold_rows))


def slope_section() -> str:
    """Returns the section on the sloped premium and the maximum distance."""
    from gstops import slope

    rows = []
    for r in io.read_rows("slope.csv"):
        d, base, m, top = r["min_distance_bps"], r["base_premium_bps"], int(r["slope_milli"]), r["max_distance_bps"]
        double = f(slope.premium_tenth(base, m, 2 * d, d) / 10) if 2 * d <= top else "-"
        rows.append([r["symbol"], f(d, 0), f(base), m, double, f(top, 0), f(r["premium_at_max_bps"]), f(r["premium_share_of_max"], 3),
                     r["priced_distances_used"], f(r["fixed_premium_max_distance_bps"], 0)])
    return ("## Sloped premium\n\n" + table(["Market", "Min distance bps", "Premium at min bps", "Slope milli", "Premium at 2x min bps", "Max distance bps",
                                             "Premium at max bps", "Share of max distance", "Priced distances used", "Fixed-premium max bps"], rows))


def stress_section() -> str:
    """Returns the section on the widening of the minimum distance at stress levels."""
    rows = [[r["asset_class"], r["level"], r["markets"], f(r["median_multiple"], 2), f(r["max_multiple"], 2), f(r["proposed_multiple"], 1)] for r in io.read_rows("stress_widening.csv")]
    return "## Stress widening\n\n" + table(["Class", "Level", "Markets", "Median multiple", "Max", "Proposed"], rows)


def caps_section() -> str:
    """Returns the sections on the caps per market, the worst joint weeks and the worst week at the caps."""
    rows = [[r["symbol"], f"{r['mix_share'] * 100:.2f}%", f(r["worst_gap_down_bps"], 0), f(r["worst_gap_up_bps"], 0), f(r["min_distance_bps"], 0),
             f(r["worst_shortfall_bps"], 0), f(r["cap_over_house_cap"], 3)] for r in io.read_rows("caps_market.csv")]
    nav = [[f"{r['nav'] / 1e6:.1f}M", r["book_share"], r["history"], r["side"], f"{r['gs_notional'] / 1e6:.1f}M", f"{r['unconstrained_notional'] / 1e6:.1f}M",
            f"{r['worst_week_shortfall'] / 1e6:.2f}M", f"{r['worst_week_share_of_nav'] * 100:.2f}%"] for r in io.read_rows("caps_nav.csv") if r["book_share"] == 0.25 and r["side"] in ("long", "adverse")]
    weeks = [[r["week"], f(r["mix_shortfall_bps"], 0), f(r["mix_ordinary_loss_bps"], 0)] for r in io.read_rows("caps_joint_weeks.csv")]
    total = io.read_json("caps_total.json")
    return ("## Caps\n\n" + table(["Market", "Mix", "Worst gap down bps", "Worst gap up bps", "Min distance bps", "Worst shortfall bps", "Cap over house cap"], rows)
            + f"\n\nTotal cap over the total house cap: {total['total_cap_over_house_cap']:.3f}\n\n## Worst joint weeks (launch mix, long history)\n\n"
            + table(["Week", "Guaranteed-stop shortfall bps of notional", "Ordinary gap loss bps of notional"], weeks)
            + "\n\n## Worst week at the caps, share of positions with a stop 25%\n\n"
            + table(["NAV", "Book share", "History", "Side", "Notional held", "Unconstrained", "Worst week", "Share of NAV"], nav))


def events_section() -> str:
    """Returns the sections on earnings gaps, the checked share's largest gaps and its row without them."""
    window = [[r["symbol"], r["releases"], f(r["mean_abs_gap_bps"], 0), r["window_releases"], f(r["window_mean_abs_gap_bps"], 0), f(r["window_over_history"], 2)]
              for r in io.read_rows("earnings_window.csv")]
    largest = [[r["symbol"], r["date"], f(r["hourly_gap_bps"], 0), f(r["daily_gap_bps"], 0)] for r in io.read_rows("largest_gaps.csv")]
    sens = [[r["symbol"], r["scenario"], r["gaps_changed"], f(r["min_distance_bps"], 0), f(r["premium_bps"]), f(r["max_distance_bps"], 0)] for r in io.read_rows("gap_sensitivity.csv")]
    return ("## Earnings gaps in the window against the history\n\n"
            + table(["Share", "Releases", "Mean absolute gap bps", "In window", "Window mean bps", "Window over history"], window)
            + "\n\n## The checked share's largest gaps in the window\n\n" + table(["Share", "Date", "Hourly bars bps", "Daily bars bps"], largest)
            + "\n\n## The checked share's row with its largest gaps changed\n\n" + table(["Share", "Scenario", "Gaps changed", "Min distance bps", "Premium bps", "Fixed-premium max distance bps"], sens))


def write() -> None:
    """Writes `results/report.md` from the sections, in the order of their functions in this module."""
    (RESULTS / "report.md").write_text("# Guaranteed stops: results\n\n" + "\n\n".join(s() for s in (gap_section, premium_section, slope_section, stress_section, caps_section, events_section)) + "\n")

"""Writes `results/report.md`, which holds every table that the README draws on, from the stages' files.

Each section reads the CSV and JSON files that one stage of `run.py` wrote to the results directory. The file
`results/proposal.toml` is written by hand. `tests/test_models.py` holds its values to the values that the stages
give.

This module does not run any simulation or fit. The stages of `run.py` do that, and this module formats the files
that they wrote. It computes only the 10x and 100x cost columns of the chain table, and the exact and no-view shares
of the tolerance table.
"""

import csv
import json
import math
from pathlib import Path


def read(results: Path, name: str) -> list[dict]:
    """Returns the rows of the CSV file `name` in `results`, as dictionaries of strings."""
    with (results / name).open() as fh:
        return list(csv.DictReader(fh))


def money(x) -> str:
    """Returns dollars as text, with a `k`, `M` or `B` suffix from a thousand up, or `never` for infinity."""
    x = float(x)
    if math.isinf(x):
        return "never"
    if x < 0:
        return "-" + money(-x)
    if abs(x) >= 1e9:
        return f"${x / 1e9:.2f}B"
    if abs(x) >= 1e6:
        return f"${x / 1e6:.2f}M"
    if abs(x) >= 1e3:
        return f"${x / 1e3:.0f}k"
    return f"${x:.2f}"


def share(x) -> str:
    """Returns a share as text.

    A share of zero gives `0`. A share below 0.001 gives the fraction, not a percentage, in scientific notation.
    Any other share gives a percentage with two decimals.
    """
    x = float(x)
    if x == 0:
        return "0"
    if x < 1e-3:
        return f"{x:.1e}"
    return f"{x * 100:.2f}%"


def table(header: list[str], rows: list[list]) -> str:
    """Returns a Markdown table with the given header and rows."""
    out = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows]
    return "\n".join(out)


def chain_section(results: Path) -> str:
    """Returns the chain section, with the prices that were read and the gas and dollar cost of each operation."""
    rows = read(results, "chain.csv")
    c = json.loads((results / "chain.json").read_text())
    body = [
        f"Arbitrum One read at block {c['one']['block']}: base fee {c['one']['base_fee_wei'] / 1e9:.3f} gwei, Ethereum "
        f"base fee estimate {c['one']['l1_base_fee_estimate_wei'] / 1e9:.3f} gwei, a transaction's gas limit "
        f"{c['max_tx_gas_limit']:,}, the chain's sustained {c['speed_limit_per_second']:,} gas a second, ETH-USD "
        f"${c['eth_usd']:,.2f}. The largest transaction data the sequencer included was {c['fit']['max_tx_bytes']:,} bytes.",
        "",
        table(["What", "Transactions", "Gas", "Of it, data", "At today's prices", "At 10x", "At 100x"],
              [[r["what"], r["transactions"], f"{float(r['gas']):,.0f}", f"{float(r['data_gas']):,.0f}",
                money(r["usd"]), money(float(r["usd"]) * 10), money(float(r["usd"]) * 100)]
               for r in rows if r["congestion"] == "1"]),
    ]
    return "\n".join(body)


def window_section(results: Path) -> str:
    """Returns the window and cap section.

    It gives the chance that no challenge lands, the attacker's take, and the delay of honest withdrawals.
    """
    rows = read(results, "window.csv")
    out = []
    titles = {"random": "attack at a random time", "provider_outage": "attack as a provider's outage starts",
              "data_outage": "attack as the shared market data's outage starts"}
    pairs = list(dict.fromkeys((r["fault"], r["timing"]) for r in rows))
    for fault, timing in pairs:
        title = titles[timing]
        label = {"proof or replay": "a proof or replay fault", "availability": "an availability fault",
                 "price": "a price fault, the watchers sharing one market data path",
                 "price, a data path each": "a price fault, each watcher on a market data path of its own"}[fault]
        sel = [r for r in rows if r["timing"] == timing and r["flow"] == "launch" and r["replay"] == "measured"
               and r["fault"] == fault and r["cap"] == "0.1"]
        sets = list(dict.fromkeys(r["watchers"] for r in sel))
        windows = sorted({int(r["window_min"]) for r in sel})
        out.append(f"Chance no challenge lands within the window, {label}, {title}, launch flow:\n")
        out.append(table(["Watchers"] + [f"{w} min" for w in windows],
                         [[s] + [share(next(r["p_missed"] for r in sel if r["watchers"] == s and int(r["window_min"]) == w))
                                 for w in windows] for s in sets]))
        out.append("")
    sel = [r for r in rows if r["timing"] == "random" and r["flow"] == "launch" and r["replay"] == "measured"
           and r["fault"] == "proof or replay" and r["window_min"] == "60"]
    out.append("Mean take and the 99.9th percentile take per attack at a 60-minute window, launch vault:\n")
    out.append(table(["Watchers", "Cap", "Mean take", "99.9th percentile"],
                     [[r["watchers"], share(r["cap"]), money(r["mean_take"]), money(r["p999_take"])] for r in sel]))
    out.append("")
    delays = read(results, "window_honest_delays.csv")
    out.append("Honest withdrawals the cap holds for a day, over the reference venue's full days:\n")
    out.append(table(["Cap a day", "Days it binds", "Withdrawn dollars that wait"],
                     [[share(r["cap"]), share(r["days_bound"]), share(r["dollars_waiting"])] for r in delays]))
    return "\n".join(out)


def holds_section(results: Path) -> str:
    """Returns the bonds section.

    It gives each hold's length and cost, the longest hold that a budget buys, and the cost of raising bonds.
    """
    h = json.loads((results / "holds.json").read_text())
    rows = read(results, "holds.csv")
    out = [table(["Kind", "Hold"], [[k, f"{v:.2f} h"] for k, v in h["hold_h"].items()]), ""]
    out.append("What one hold of an honest checkpoint costs at launch flow:\n")
    sel = [r for r in rows if r["flow"] == "launch"]
    out.append(table(["Kind", "Distributions", "Flow lost while held", "Withdrawals held", "Users' time value",
                      "House", "Interim bond"],
                     [[r["kind"], r["distributions"], share(r["flow_loss"]), money(r["withdrawals_held"]),
                       money(r["users"]), money(r["house"]), money(r["interim_bond"])] for r in sel]))
    out.append("\nThe longest hold a griefer buys, each kind's bond doubling after every loss:\n")
    bought = read(results, "holds_bought.csv")
    out.append(table(["Bonds", "Budget", "Every price vote inconclusive", "Largest multiple", "Hours held", "Spent"],
                     [[r["bonds"], money(r["budget"]), r["inconclusive_votes"], r["max_multiple"],
                       f"{float(r['held_h']):,.0f}", money(r["spent"])] for r in bought]))
    out.append("\nWhat raising a kind's bond costs before an attack:\n")
    out.append(table(["Bonds", "Kind", "Multiple", "Cost", "Bond an honest challenger then posts"],
                     [[r["bonds"], r["kind"], r["multiple"], money(r["cost"]), money(r["bond_then"])]
                      for r in read(results, "holds_inflation.csv")]))
    return "\n".join(out)


def watchers_section(results: Path) -> str:
    """Returns the watchers section, with a watcher's yearly costs and the break-even reward and self-bond."""
    rows = read(results, "watchers.csv")
    w = json.loads((results / "watchers.json").read_text())
    out = [f"A watcher's costs a year: {money(w['cost_per_year']['crypto only'])} for crypto only, "
           f"{money(w['cost_per_year']['every class'])} for every class.", ""]
    out.append(table(["Watcher", "Faults a year", "Watchers racing", "Break-even reward a fault",
                      "Self-bond at $0.01 a MONKEY"],
                     [[r["watcher"], r["faults_per_year"], r["competitors"], money(r["break_even_reward"]),
                       "never" if math.isinf(float(r["self_bond_monkey_at_0.01"])) else f"{float(r['self_bond_monkey_at_0.01']):,.0f}"]
                      for r in rows]))
    return "\n".join(out)


def vote_section(results: Path) -> str:
    """Returns the vote section, with the staked value at which corrupting the vote costs more than the vault holds."""
    rows = read(results, "vote.csv")
    out = []
    for flow in ("launch", "10x"):
        sel = [r for r in rows if r["flow"] == flow and r["depth_share"] == "1" and r["crash"] == "0.5"]
        out.append(f"Staked value at which keeping a false checkpoint costs more than the vault ({money(sel[0]['take'])}), "
                   f"{flow} flow, buying the staked value's worth doubling MONKEY's price, MONKEY falling by half:\n")

        def needed(x):
            return money(float(x))

        out.append(table(["Rules", "Owner's share", "Others voting", "Weight to block", "Atomistic bribes",
                          "Bribes that count the fall"],
                         [[r["rules"], share(r["owner_share"]), share(r["other_turnout"]), share(r["block_share"]),
                           needed(r["staked_needed_atomistic"]), needed(r["staked_needed_internalised"])] for r in sel]))
        out.append("")
    return "\n".join(out)


def tolerance_section(results: Path) -> str:
    """Returns the tolerance section, or a note that nothing is summarised when `tolerance.json` does not exist."""
    path = results / "tolerance.json"
    if not path.exists():
        return "No recording summarised yet."
    t = json.loads(path.read_text())
    out = ["Each vantage point's distance from the node's logged quotes, in bps, over every recorded hour:\n"]
    obs = [r for r in t["observers"] if r["hours"] == "all"]
    out.append(table(["Vantage point", "Market", "Source", "Quotes", "Exact", "No view", "Median", "99th", "99.9th",
                      "99.99th", "Largest"],
                     [[r["vantage"], r["symbol"], r["source"], f"{r['quotes']:,}", share(r["exact"] / max(r["quotes"], 1)),
                       share(r["no_view"] / max(r["quotes"], 1)), r["p50"], r["p99"], r["p99.9"], r["p99.99"], r["largest"]]
                      for r in obs]))
    rules = [r for r in t["rules"] if r["hours"] == "all"]
    out.append("\nEach rule's honest distance outside the published trade range, in bps, and the windows with no trade:\n")
    out.append(table(["Market", "Source", "Rule", "Quotes", "Empty", "99.99th outside", "Largest outside",
                      "Median room", "99th room"],
                     [[r["symbol"], r["source"], r["rule"], f"{r['quotes']:,}", share(r["empty_share"]),
                       r["p99.99_outside"], r["largest_outside"], r["median_room"], r["p99_room"]] for r in rules]))
    for band in ("calm", "top 1%"):
        sel = [r for r in t["rules"] if r["hours"] == band]
        if sel:
            out.append(f"\nThe same in the {band} hours:\n")
            out.append(table(["Market", "Source", "Rule", "Quotes", "Empty", "Largest outside", "Median room"],
                             [[r["symbol"], r["source"], r["rule"], f"{r['quotes']:,}", share(r["empty_share"]),
                               r["largest_outside"], r["median_room"]] for r in sel]))
    if t.get("trade_gaps"):
        out.append("\nThe longest each venue went without a published trade, over every fetched hour and over the "
                   "hours no halt overlaps (a gap of five minutes or more):\n")
        out.append(table(["Market", "Venue", "Hours", "Longest gap", "Outside halts"],
                         [[r["market"], r["venue"], r["hours"], f"{r['longest_s']:.1f} s",
                           f"{r.get('longest_outside_halts_s', math.nan):.1f} s"] for r in t["trade_gaps"]]))
    if t.get("largest_outside_halts"):
        out.append("\nEach trade rule's largest honest distance outside the range, in bps, over the hours in which "
                   "no halt of the source's venue falls:\n")
        markets = sorted({m for v in t["largest_outside_halts"].values() for m in v})
        out.append(table(["Rule"] + [m.replace("|", " ") for m in markets],
                         [[rule] + [values.get(m, math.nan) for m in markets]
                                              for rule, values in sorted(t["largest_outside_halts"].items())]))
    rows = []
    for flow_name, tests in t.get("aggregate", {}).items():
        for symbol, a in tests.items():
            rows.append([flow_name, symbol, "all", a["hours"], f"{a['hourly_mean_size_bps']:.2f}",
                         f"{a['hourly_spread_bps']:.2f}", f"{a['independent_fills']:.0f}", f"{a['catches_bps']:.2f}",
                         f"{a['failures_if_spread_wider']:.1f}"])
            for k, b in sorted(a.get("strata", {}).items()):
                bound = f"{b['catches_bps']:.2f}" if "catches_bps" in b else "not set"
                fills = f"{b['independent_fills']:.0f}" if "independent_fills" in b else "-"
                wider = f"{b['failures_if_spread_wider']:.1f}" if "failures_if_spread_wider" in b else "-"
                rows.append([flow_name, symbol, k, b["hours"], f"{b['hourly_mean_size_bps']:.2f}",
                             f"{b['hourly_spread_bps']:.2f}", fills, bound, wider])
    if rows:
        out.append("\nThe hourly fill test's honest statistic, the mean size of the index's distance over an hour's "
                   "fills in bps, by volatility stratum (0 the calm half of the year's hours, 4 the top 1%), and the "
                   "bound each stratum's hours set; a stratum with too few hours sets none:\n")
        out.append(table(["Flow", "Market", "Stratum", "Hours", "Hourly mean", "Spread of hourly means",
                          "Independent fills an hour", "Bound", "Failures if the spread is 25% wider"], rows))
    out.append(f"\nProposal: {json.dumps(t['proposal'])}")
    return "\n".join(out)


def skew_section(results: Path) -> str:
    """Returns the skew section, or an empty string when `skew.csv` does not exist.

    The section has the skew on client fills and on the signer's own fills for each rule. It adds the table for
    the hourly size test when `skew_size_test.csv` exists.
    """
    path = results / "skew.csv"
    if not path.exists():
        return ""
    rows = read(results, "skew.csv")

    def skew_bps(x):
        # Under the size test, the skews on crypto are chosen jointly. They are the most that the hour's bound lets
        # pass, so the file holds NaN instead of one skew.
        return "joint" if math.isnan(float(x)) else f"{float(x):.2f} bps"

    out = table(["Rule", "Flow", "Class", "Skew on client fills", "Skimming clients a day", "Skew on own fills",
                 "Own fills a day, net of diluting", "At stress level 2"],
                 [[r["tolerance"], r["flow"], r["class"], skew_bps(r["skim_skew_bps"]), money(r["skim_per_day"]),
                   skew_bps(r["round_trip_skew_bps"]), money(r["own_round_trips_per_day"]),
                   money(r["own_round_trips_level_2_per_day"])] for r in rows])
    if not (results / "skew_size_test.csv").exists():
        return out
    markets = read(results, "skew_size_test.csv")
    def headroom(x):
        return "untested" if math.isinf(float(x)) else f"{float(x):.2f} bps"

    def binding(x):
        # The value is NaN when no first spread on the search grid, which ends at 25 bps, makes the bound bind. That
        # includes a stratum with no bound, whose headroom is unlimited.
        return "none" if math.isnan(float(x)) else f"{float(x):.1f} bps"

    return out + "\n\nUnder the hourly size test, by crypto market and volatility stratum at the proposed bounds, " \
        "each stratum at its share of the year's hours: whether the bound binds, a fill at the first spread's skew " \
        "raising the mean size past the headroom so that diluting costs something, and the hour the signer " \
        "chooses, with the narrowest first spread that would bind. A stratum with no bound that applies is " \
        "untested:\n\n" + table(
            ["Flow", "Market", "Stratum", "Share of hours", "Headroom", "Rise at the first spread", "Binds",
             "Spread that binds", "Round trips pay", "Client skew", "Own skew", "Own notional an hour",
             "Diluting skew", "Diluting notional an hour", "Diluting cost a day", "Skimming clients a day",
             "Own fills a day, net"],
            [[r["flow"], r["market"], r.get("stratum", "all"), share(float(r.get("share", 1.0))),
              headroom(r["headroom_bps"]), f"{float(r['rise_at_spread_bps']):.2f} bps", r["binds"],
              binding(r.get("binding_spread_bps", "nan")),
              r["trips_pay"], f"{float(r['client_skew_bps']):.2f} bps", f"{float(r['own_skew_bps']):.2f} bps",
              money(r["own_notional_per_hour"]), f"{float(r['dilution_skew_bps']):.2f} bps",
              money(r["dilution_notional_per_hour"]), money(r["dilution_cost_per_day"]), money(r["skim_per_day"]),
              money(r["own_per_day"])] for r in markets])


def main(results: Path):
    """Writes `report.md` in `results`, with one section for each stage."""
    sections = [
        ("Chain limits and costs", chain_section),
        ("The window and the cap", window_section),
        ("Bonds", holds_section),
        ("Watchers' rewards", watchers_section),
        ("The vote", vote_section),
        ("Price tolerances", tolerance_section),
        ("A skew inside the tolerance", skew_section),
    ]
    out = ["# Watcher calibration: every table", ""]
    for title, section in sections:
        out += [f"## {title}", "", section(results), ""]
    (results / "report.md").write_text("\n".join(out).rstrip() + "\n")

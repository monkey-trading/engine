"""Runs the watcher calibration's stages. Each stage writes its tables to `results/`.

The study sizes the values that the paid watchers rely on: the challenge window and cap, the bonds, the price
tolerance and the vote. Each stage reads committed files only, and the Monte Carlo is seeded, so a second run
writes the same files.

Usage (from a virtualenv with requirements.txt, in this directory):
    python -I run.py <stage> [...]

Stages, with the main input file that a stage reads from `data/derived/` or `results/`. A stage reads other files
too. For example, `chain` also reads `data/derived/chain_checkpoint.json`. The `window` and `holds` stages
also read the cap calibration's files. The `skew` stage also reads the production genesis, through `model/flow.py`.
    chain       publication and checkpoint costs on Arbitrum One     data/derived/chain_measure.json
    window      the window and cap against N watchers (Monte Carlo)   data/derived/replay_bench.json
    holds       bonds against griefing
    watchers    a watcher's costs against slashed-collateral rewards
    vote        corrupting the staker vote against what it takes
    tolerance   each class's honest quote distance, by vantage point   data/derived/quotes.npz, references.npz
    skew        what a skew just inside each tolerance takes          results/tolerance.json
    report      results/report.md (results/proposal.toml is written by hand; the tests hold it to the stages)
    all         every stage in that order

No stage needs the network.

This script does not fetch or derive data. The scripts in `fetch/`, `derive/` and `chain/` do that.
"""

import csv
import json
import math
import statistics
import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from model import chain, holds, skew, vote, watchers, window  # noqa: E402
from model import flow  # noqa: E402

DERIVED = HERE / "data" / "derived"
RESULTS = HERE / "results"

# The vault's USDC is the house's liquidity floor (`ops/runbooks/production-deployment.toml`) plus its clients'
# balances. The client balances are $45.4M of USDC, which is what the cap calibration's reference venue held at the
# flow that study carries over (`research/cap-calibration/README.md`). At ten times launch flow they are ten times
# that.
LIQUIDITY_FLOOR = 30_500_000
CLIENT_BALANCES = 45_360_000
FLOWS = {"launch": 1.0, "10x": 10.0}
# The log's commands a second, at launch flow and at ten times it (`ops/runbooks/sev-snp-host.md`).
COMMANDS_PER_S = {"launch": 87.0, "10x": 263.0}
# The house's distributions a day, in dollars, taken from the launch-cap study's retained-NAV runs. The low figure is
# tier 0 on target flow, and the high figure is tier 3 on current flow (`research/launch-caps/README.md`, "Retained
# NAV and the honest share").
DISTRIBUTIONS_PER_DAY = {"low": 68.0e6 / 90, "high": 548e6 / 90}
WINDOWS_MIN = (10, 15, 30, 60, 120, 240, 480)
CAPS = (0.05, 0.10, 0.20, 0.33)
INTERIM_TOLERANCE_BPS = {"crypto": 25.0, "fx": 5.0, "index": 10.0, "commodity": 10.0, "equity": 10.0}


def vault(flow_name: str) -> float:
    """Returns the vault's USDC, in dollars, at the named flow."""
    return LIQUIDITY_FLOOR + CLIENT_BALANCES * FLOWS[flow_name]


def write_csv(name: str, rows: list[dict]):
    """Writes `rows` to the CSV file `name` in `results/`, with floats to six significant digits."""
    RESULTS.mkdir(exist_ok=True)
    keys = list(rows[0])
    with (RESULTS / name).open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=keys, lineterminator="\n")
        w.writeheader()
        for r in rows:
            w.writerow({k: (f"{v:.6g}" if isinstance(v, float) else v) for k, v in r.items()})


def write_json(name: str, data):
    """Writes `data` as sorted, indented JSON to the file `name` in `results/`."""
    RESULTS.mkdir(exist_ok=True)
    (RESULTS / name).write_text(json.dumps(data, indent=1, sort_keys=True, default=float) + "\n")


def eth_usd() -> float:
    """Returns ETH-USD's index at the time the gas was read.

    The value is the mean of the last mid of each source, Coinbase and Kraken, from the recording node's log.
    `derive/chain.py` writes it into the measurement file beside the prices.
    """
    return float(json.loads((DERIVED / "chain_measure.json").read_text())["eth_usd"])


def stage_chain():
    """Writes the gas and dollar cost of publishing ranges and posting checkpoints.

    The cost is at 1, 10 and 100 times today's gas.
    """
    f = chain.fit(DERIVED / "chain_measure.json")
    eth = eth_usd()
    base_fee = f.one["base_fee_wei"]
    rows = []
    # Two ranges come first. One has 1,000 commands and one has 1 MB. Two checkpoint intervals of 20 minutes
    # follow, at launch flow and at ten times it.
    for label, entries, entry_bytes in (
        ("range: 1,000 commands of 800 bytes", 1000, 800),
        ("range: 1 MB of 800-byte commands", 1250, 800),
        ("interval: 20 minutes at launch flow", int(87 * 1200), 800),
        ("interval: 20 minutes at 10x flow", int(263 * 1200), 800),
    ):
        g = chain.publication_gas(f, entry_bytes, entries)
        for congestion in (1, 10, 100):
            rows.append({"what": label, "congestion": congestion, **g,
                         "usd": chain.dollars(g["gas"] * congestion, base_fee, eth)})
    posts = json.loads((DERIVED / "chain_checkpoint.json").read_text())["posts"]
    measured_post = [p for p in posts if p["has_parent"]][-1]
    first_post_excess = [p for p in posts if not p["has_parent"]][0]["gas_used"] - measured_post["gas_used"]
    for hybrid in (False, True):
        for v3 in (False, True):
            g = chain.checkpoint_gas(f, measured_post, hybrid, v3, first_post_excess)
            label = f"checkpoint {'v3' if v3 else 'v2'} {'hybrid' if hybrid else 'ECDSA'}"
            for congestion in (1, 10, 100):
                rows.append({"what": label, "congestion": congestion, "transactions": 1,
                             "calldata_bytes": g["calldata_bytes"], "execution_gas": g["execution_gas"],
                             "data_gas": g["data_gas"], "gas": g["gas"],
                             "usd": chain.dollars(g["gas"] * congestion, base_fee, eth)})
    measured = json.loads((DERIVED / "chain_checkpoint.json").read_text())
    for post in measured["posts"]:
        gas = post["gas_used"] + post["one_l1_gas"]
        label = f"checkpoint v2 ECDSA, measured, {'with' if post['has_parent'] else 'without'} a parent"
        for congestion in (1, 10, 100):
            rows.append({"what": label, "congestion": congestion, "transactions": 1,
                         "calldata_bytes": post["calldata_bytes"], "execution_gas": post["gas_used"],
                         "data_gas": post["one_l1_gas"], "gas": gas, "usd": chain.dollars(gas * congestion, base_fee, eth)})
    write_csv("chain.csv", rows)
    write_json("chain.json", {"fit": {k: v for k, v in f.__dict__.items() if k != "one"}, "one": f.one, "eth_usd": eth,
                              "max_tx_gas_limit": f.one["max_tx_gas_limit"],
                              "speed_limit_per_second": f.one["speed_limit_per_second"]})


def replay_rates() -> dict[str, float]:
    """Returns the replay's rate in commands a second at launch scale, for launch flow's log and for ten times it.

    `derive/replay.py` reads the rates from the output of the replay benchmark.
    """
    bench = json.loads((DERIVED / "replay_bench.json").read_text())
    return {name: float(bench[name]["commands_per_s"]) for name in FLOWS}


WATCHER_SETS = {
    # Two independent watchers, each on three of five chain providers. This is the fewest independent watchers
    # that the launch relies on.
    "2 watchers, 3 providers each": (2, "failover"),
    "3 watchers, 3 providers each": (3, "failover"),
    "1 watcher, 3 providers": (1, "failover"),
    "2 watchers, one shared provider": (2, "shared"),
    "3 watchers, one shared provider": (3, "shared"),
    "2 watchers, a provider each": (2, "independent"),
}


def stage_window(attacks: int = 2_000_000, horizon_years: float = 5000):
    """Writes the chance that no challenge lands and the attacker's take, for each watcher setup, window and cap."""
    rates = replay_rates()
    rows, summary = [], {}
    for set_name, (n, kind) in WATCHER_SETS.items():
        ws, providers = window.provider_setups(n, kind)
        for fault, grace, data, shared in (("proof or replay", 0.0, None, True), ("availability", 300.0, None, True),
                                           ("price", 0.0, window.DATA, True),
                                           ("price, a data path each", 0.0, window.DATA, False)):
            for flow_name in FLOWS:
                measured = rates[flow_name]
                for replay_name, replay_per_s in (("measured", measured), ("a fifth of it", measured / 5)):
                    if fault != "proof or replay" and replay_name != "measured":
                        continue
                    setup = window.Setup(ws, providers, grace_s=grace, commands_per_s=COMMANDS_PER_S[flow_name],
                                         replay_per_s=replay_per_s, data=data, data_shared=shared)
                    timings = ("random", "provider_outage") + (("data_outage",) if data and shared else ())
                    for timing in timings:
                        landings, _ = window.simulate(setup, None, horizon_years, attacks, seed=1683, timing=timing)
                        for w_min in WINDOWS_MIN:
                            missed = landings >= w_min * 60
                            for cap in CAPS:
                                take = window.take(landings, w_min * 60, cap, vault(flow_name))
                                rows.append({
                                    "watchers": set_name, "fault": fault, "flow": flow_name, "replay": replay_name,
                                    "timing": timing, "window_min": w_min, "cap": cap, "attacks": len(landings),
                                    "p_missed": float(missed.mean()),
                                    "p_past_a_day": float((landings >= window.DAY_S).mean()),
                                    "mean_take": float(take.mean()),
                                    "p999_take": float(np.quantile(take, 0.999)),
                                })
    write_csv("window.csv", rows)
    daily = reference_withdrawals()
    delays = [{"cap": cap, **window.honest_delays(daily, vault("launch"), cap)} for cap in CAPS + (0.5,)]
    write_csv("window_honest_delays.csv", delays)
    write_json("window.json", {"replay_per_s": rates, "vault": {k: vault(k) for k in FLOWS},
                               "reference_withdrawals": daily})


def reference_withdrawals() -> list[float]:
    """Returns the cap calibration's reference venue's withdrawals, in dollars, on each of its full days.

    The values come from `research/cap-calibration/data/derived/papertrade_daily.csv`.
    """
    with (flow.CAP_STUDY / "papertrade_daily.csv").open() as fh:
        return [float(r["withdrawals_usd"]) for r in csv.DictReader(fh) if r["full_day"] == "True"]


def stage_holds():
    """Writes each hold's length and cost, the longest hold that a budget buys, and the cost of raising bonds."""
    interval = COMMANDS_PER_S["launch"] * 1200
    hold = {
        # A range of 1 MB becomes 1,100,100 bytes of calldata once ABI-encoded (`chain.publication_gas`).
        "availability": holds.availability_hold_s(1_100_100),
        "price": holds.vote_hold_s(),
        "replay": holds.replay_hold_s(interval),
    }
    interim = {"availability": 5_000.0, "price": 25_000.0, "replay": 25_000.0}
    rows = []
    for flow_name, scale in FLOWS.items():
        withdrawals = withdrawals_per_day() * scale
        for dist_name, dist in DISTRIBUTIONS_PER_DAY.items():
            for flow_loss in (0.1, 0.25, 0.5):
                for kind, h in hold.items():
                    c = holds.hold_cost(h, withdrawals, dist * scale, flow_loss, time_value_per_year=0.10)
                    rows.append({"flow": flow_name, "distributions": dist_name, "flow_loss": flow_loss, "kind": kind,
                                 "hold_h": h / 3600, "interim_bond": interim[kind], **c,
                                 "bond_to_match": c["total"]})
    write_csv("holds.csv", rows)
    bought = []
    kinds = [holds.Kind(k, interim[k], hold[k]) for k in hold]
    bond_sets = {
        "interim": kinds,
        "proposed": [holds.Kind(k, PROPOSED_BONDS[k], hold[k], PROPOSED_INCONCLUSIVE_FORFEIT) for k in hold],
        # The proposed bonds with the interim forfeit of 20%, to show what the forfeit alone buys.
        "proposed bonds, 20% forfeit": [holds.Kind(k, PROPOSED_BONDS[k], hold[k], 0.2) for k in hold],
    }
    for bonds, set_kinds in bond_sets.items():
        for budget in (1e5, 1e6, 1e7, 1e8):
            for inconclusive in (False, True):
                for max_multiple in (math.inf, 32, 8, 4, 2):
                    held, spent, count = holds.bought_hold(set_kinds, budget, inconclusive, max_multiple)
                    # Bonds halve after a quiet month, which can make a long hold cheaper. The result is the longer
                    # hold of the exact search without halving and the search with it.
                    halved, halved_spent, halved_count = holds.halving_hold(set_kinds, budget, inconclusive,
                                                                            max_multiple)
                    with_halvings = halved > held
                    if with_halvings:
                        held, spent, count = halved, halved_spent, halved_count
                    bought.append({"bonds": bonds, "budget": budget, "inconclusive_votes": inconclusive,
                                   "max_multiple": max_multiple, "held_h": held / 3600, "spent": spent,
                                   "with_halvings": with_halvings,
                                   **{f"n_{k}": v for k, v in count.items()}})
    write_csv("holds_bought.csv", bought)
    sustained = [{"bonds": bonds, "kind": k.name, "bond": k.bond, "held_h_per_year": h / 3600, "spend_per_year": s}
                 for bonds, set_kinds in bond_sets.items() for k in set_kinds
                 for h, s in [holds.sustained_hold_per_year(k)]]
    write_csv("holds_sustained.csv", sustained)
    inflation = [{"bonds": bonds, "kind": k.name, "multiple": m, "cost": holds.inflation_cost(k, m),
                  "bond_then": k.bond * m}
                 for bonds, set_kinds in bond_sets.items() for k in set_kinds for m in (2, 4, 8, 32, 128, 1024)]
    write_csv("holds_inflation.csv", inflation)
    write_json("holds.json", {"hold_h": {k: v / 3600 for k, v in hold.items()}, "interval_commands": interval,
                              "withdrawals_per_day": withdrawals_per_day()})


# The bonds this study proposes (`results/proposal.toml`). Each is at least the house's loss over one hold, at the low
# distributions and with a tenth of the flow lost. The availability bond equals the interim bond, which is past the
# gas of the publication.
PROPOSED_BONDS = {"availability": 5_000.0, "price": 100_000.0, "replay": 50_000.0}
PROPOSED_INCONCLUSIVE_FORFEIT = 0.8
PROPOSED_MAX_MULTIPLE = 8

def withdrawals_per_day() -> float:
    """Returns the median full day of withdrawals of the cap calibration's reference venue (`reference_withdrawals`)."""
    return statistics.median(reference_withdrawals())


def stage_watchers():
    """Writes a watcher's break-even reward and self-bond, and what the operator pays to cover the watchers."""
    rows = []
    for name, costs in (("crypto only", watchers.CRYPTO_ONLY), ("every class", watchers.EVERY_CLASS)):
        for faults in (0.0, 0.1, 0.5, 1.0, 4.0):
            for competitors in (1, 3, 10):
                reward = watchers.break_even_reward(costs, faults, competitors)
                row = {"watcher": name, "cost_per_year": costs.per_year, "faults_per_year": faults,
                       "competitors": competitors, "break_even_reward": reward}
                for price in (0.001, 0.01, 0.1):
                    row[f"self_bond_monkey_at_{price}"] = watchers.break_even_self_bond_monkey(costs, faults, competitors, price)
                rows.append(row)
    write_csv("watchers.csv", rows)
    # Every watcher that the window relies on must be able to post a bond that an attacker has inflated. These are
    # the operator's watcher and the two independent of it. Each therefore holds the capital for the largest
    # multiple.
    write_json("watchers.json", {
        "cover_by_largest_multiple": {m: watchers.operator_cover(watchers.able_after_inflation(m), 2) for m in (2, 4, 8)},
        "cost_per_year": {"crypto only": watchers.CRYPTO_ONLY.per_year, "every class": watchers.EVERY_CLASS.per_year,
                          "after inflation": watchers.able_after_inflation(PROPOSED_MAX_MULTIPLE).per_year},
        "bond_capital": {"proposed": watchers.PROPOSED_BOND_CAPITAL,
                         "after inflation": watchers.able_after_inflation(PROPOSED_MAX_MULTIPLE).bond_capital}})


def stage_vote():
    """Writes the weight to block or strike, and the staked value that makes corrupting the vote too costly.

    Corrupting the vote is too costly when it costs more than the vault holds.
    """
    rows = []
    rules = {
        "majority 1/2, quorum 20%": vote.Rules(0.20, 0.5, 0.10),
        "majority 2/3, quorum 20%": vote.Rules(0.20, 2 / 3, 0.10),
        "majority 1/2, quorum 10%": vote.Rules(0.10, 0.5, 0.10),
        "majority 1/2, quorum 30%": vote.Rules(0.30, 0.5, 0.10),
        "majority 1/2, quorum 20%, slash 25%": vote.Rules(0.20, 0.5, 0.25),
    }
    for flow_name in FLOWS:
        take = vault(flow_name)
        for rule_name, r in rules.items():
            for owner in (0.0, 0.25, 0.51):
                for other in (0.1, 0.3):
                    for depth_share in (0.25, 1.0):
                        for crash in (0.2, 0.5):
                            e = vote.Electorate(1e8, owner, other, 1e8 * depth_share)
                            row = {"flow": flow_name, "take": take, "rules": rule_name, "owner_share": owner,
                                   "other_turnout": other, "honest_turnout": e.honest_turnout,
                                   "depth_share": depth_share, "crash": crash,
                                   "block_share": vote.weight_to_block(e, r), "strike_share": vote.weight_to_strike(e, r)}
                            for internalised in (False, True):
                                row[f"staked_needed_{'internalised' if internalised else 'atomistic'}"] = \
                                    vote.staked_value_needed(take, e, r, crash, internalised)
                            rows.append(row)
    write_csv("vote.csv", rows)


def stage_tolerance():
    """Writes the tolerance summary from the derived quote and reference files."""
    from model import tolerance

    write_json("tolerance.json", tolerance.summarise(DERIVED / "quotes.npz", DERIVED / "references.npz"))


def stage_skew():
    """Writes what a skew just inside each tolerance takes, for each rule, flow and asset class.

    The stage reads `results/tolerance.json` when it exists. The table for the hourly size test needs that file's
    proposal and bounds. Without them, the stage writes the interim rule only.
    """
    path = RESULTS / "tolerance.json"
    summary = json.loads(path.read_text()) if path.exists() else {}
    proposal = summary.get("proposal", {})
    rows, markets = [], []
    for flow_name, scale in FLOWS.items():
        # Each rule maps to a pair. The first is the skew that client fills can carry, and the second is the skew that
        # the signer's own round trips can carry.
        candidates = {"interim": (INTERIM_TOLERANCE_BPS, INTERIM_TOLERANCE_BPS)}
        per_quote = None
        if "crypto" in proposal:
            # A quote passes anywhere within the tolerance of its window's trade range. The skew that it can carry
            # is therefore the tolerance plus the distance to the range's far edge from the venues' price, taken
            # at its median.
            per_quote = {**INTERIM_TOLERANCE_BPS, "crypto": proposal["crypto_room_bps"]}
            candidates["proposed per-quote rule"] = (per_quote, per_quote)
        for name, (skim_tol, trip_tol) in candidates.items():
            skim = skew.skim_per_day(skim_tol, scale)
            own = skew.round_trips_per_day(trip_tol, LIQUIDITY_FLOOR)
            stressed = skew.round_trips_per_day(trip_tol, LIQUIDITY_FLOOR, stressed=True)
            for c in flow.CLASSES:
                rows.append({"tolerance": name, "flow": flow_name, "class": c, "skim_skew_bps": skim_tol.get(c, 0.0),
                             "round_trip_skew_bps": trip_tol.get(c, 0.0), "skim_per_day": skim[c],
                             "own_round_trips_per_day": own[c], "own_round_trips_level_2_per_day": stressed[c]})
        # The proposal fixes the bounds that were set at launch flow, so every flow is held to those.
        tests = summary.get("aggregate", {}).get("launch", {})
        if per_quote and tests and all(math.isfinite(a["headroom_bps"]) or a.get("strata") for a in tests.values()):
            by_class, by_market = size_test_rows(flow_name, scale, tests, per_quote)
            rows += by_class
            markets += by_market
    write_csv("skew.csv", rows)
    if markets:
        write_csv("skew_size_test.csv", markets)
    else:
        # The stage removes a table that it cannot compute. Otherwise the report would show the table from an earlier
        # run.
        (RESULTS / "skew_size_test.csv").unlink(missing_ok=True)


def stratum_tests(a: dict, shares: list[float]) -> list[tuple[str, float, dict, float]]:
    """Returns the groups of hours in a year that a market's size test treats alike.

    Each group is a tuple of the stratum, its share of the year's hours, the honest distance's statistics and the
    headroom. Each volatility stratum is at the bound that its hours are held to (`applied` in
    `tolerance.aggregate`). The headroom is what that bound leaves above the stratum's honest hourly mean. A stratum
    with no bound is untested, and its headroom is unlimited.

    A stratum's statistics are those of its own hours. When it has none recorded, they are those of the stratum
    that set its bound, or otherwise the pooled statistics. Statistics with no strata hold one bound for every hour.
    """
    if not a.get("strata"):
        return [("all", 1.0, a, a["headroom_bps"])]
    out = []
    for k, share in enumerate(shares):
        bound = a.get("applied", {}).get(str(k))
        stats = a["strata"].get(str(k)) or (a["strata"][bound["from"]] if bound else a)
        headroom = bound["catches_bps"] - stats["hourly_mean_size_bps"] if bound else math.inf
        out.append((str(k), share, stats, headroom))
    return out


def size_test_rows(flow_name: str, scale: float, tests: dict, per_quote: dict) -> tuple[list[dict], list[dict]]:
    """Returns the skew rows for the hourly size test, by class and by crypto market and stratum.

    Under the hourly size test, every crypto fill's distance counts whatever its sign. The signer's skim of its
    clients, its own round trips and its own fills at no profit therefore share one bound. The result is the most
    that an hour passing the test gives, with each skew within the per-quote room.

    A day has 24 hours. Each volatility stratum's hours count at its share of the year's hours and at its own bound.
    A stratum without a bound is untested (`stratum_tests`). The other classes keep their per-quote tolerances. Their
    round trips take what the crypto positions leave of the total cap.
    """
    from model import tolerance

    daily = flow.daily_fills(scale)
    shares = tolerance.stratum_shares()
    crypto = {"skim": 0.0, "own": 0.0, "stressed": 0.0}
    markets, held = [], 0.0
    for m in flow.launch_markets():
        if m.asset_class != "crypto":
            continue
        cap = flow.market_cap(m, LIQUIDITY_FLOOR)
        holds = False
        for stratum, share, a, headroom in stratum_tests(tests[m.symbol.split("-")[0]], shares[m.symbol]):
            args = (daily[m.symbol] / 24, headroom, a["mean_bps"], a["sd_bps"], per_quote["crypto"])
            r = skew.under_size_test(*args, m.first_spread_bps, cap)
            stressed = skew.under_size_test(*args, skew.stress_spread_bps(m.first_spread_bps, 2), cap)
            day = 24 * share
            crypto["skim"] += day * r["skim"]
            crypto["own"] += day * r["own"]
            crypto["stressed"] += day * stressed["own"]
            holds = holds or bool(r["own_notional"])
            rise_at_spread = float(skew.mean_size(m.first_spread_bps, a["mean_bps"], a["sd_bps"])
                                   - skew.mean_size(0.0, a["mean_bps"], a["sd_bps"]))
            markets.append({"flow": flow_name, "market": m.symbol, "stratum": stratum, "share": share,
                            "headroom_bps": headroom, "first_spread_bps": m.first_spread_bps,
                            "rise_at_spread_bps": rise_at_spread, "binds": rise_at_spread > headroom,
                            "binding_spread_bps": skew.binding_spread(headroom, a["mean_bps"], a["sd_bps"]),
                            "trips_pay": r["trips_pay"], "skim_per_day": day * r["skim"],
                            "own_per_day": day * r["own"], "client_skew_bps": r["client_skew_bps"],
                            "own_skew_bps": r["own_skew_bps"], "own_notional_per_hour": r["own_notional"],
                            "dilution_skew_bps": r["dilution_skew_bps"],
                            "dilution_notional_per_hour": r["dilution_notional"],
                            "dilution_cost_per_day": day * r["dilution_notional"]
                            * (m.first_spread_bps - r["dilution_skew_bps"]) / 1e4 if r["dilution_notional"] else 0.0})
        # A market that holds positions for round trips in any stratum holds them at level 0's share of the cap.
        held += skew.utilisation_levels()[0][0] * cap if holds else 0.0
    others = {**INTERIM_TOLERANCE_BPS, "crypto": 0.0}
    skim = skew.skim_per_day(others, scale)
    room = flow.total_cap(LIQUIDITY_FLOOR) - held
    own = skew.round_trips_per_day(others, LIQUIDITY_FLOOR, room=room)
    stressed = skew.round_trips_per_day(others, LIQUIDITY_FLOOR, stressed=True, room=room)
    rows = []
    for c in flow.CLASSES:
        if c == "crypto":
            row = (crypto["skim"], crypto["own"], crypto["stressed"])
        else:
            row = (skim[c], own[c], stressed[c])
        rows.append({"tolerance": "hourly size test", "flow": flow_name, "class": c,
                     "skim_skew_bps": others[c] if c != "crypto" else math.nan,
                     "round_trip_skew_bps": others[c] if c != "crypto" else math.nan, "skim_per_day": row[0],
                     "own_round_trips_per_day": row[1], "own_round_trips_level_2_per_day": row[2]})
    return rows, markets


STAGES = {"chain": stage_chain, "window": stage_window, "holds": stage_holds, "watchers": stage_watchers,
          "vote": stage_vote, "tolerance": stage_tolerance, "skew": stage_skew}


def main():
    """Runs the stages named on the command line. `all` runs every stage and then writes the report."""
    names = sys.argv[1:] or ["all"]
    for name in names:
        if name == "all":
            for stage in STAGES.values():
                stage()
            from model import report

            report.main(RESULTS)
        elif name == "report":
            from model import report

            report.main(RESULTS)
        else:
            STAGES[name]()


if __name__ == "__main__":
    main()
